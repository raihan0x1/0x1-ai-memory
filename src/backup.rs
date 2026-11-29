#![deny(clippy::string_slice)]

use crate::config::write_atomic_file;
use crate::db::MemoryDb;
use crate::models::{
    normalize_client, normalize_memory_type, normalize_privacy_mode, normalize_scope,
    normalize_status,
};
use crate::project::normalize_remote_url;
use crate::scrub::{redact_secrets, scrub_and_truncate};
use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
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

fn is_project_export_allowed(raw_privacy: &str, include_local_only: bool) -> bool {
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

fn opt_normalized_remote(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_remote_url)
        .filter(|s| !s.is_empty())
}

pub fn export_portable_bundle(db: &MemoryDb, opts: &ExportOptions) -> Result<PortableBundle> {
    db.with_conn(|conn| {
        let filter_project = opts
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut stmt = conn.prepare(
            "SELECT id, name, remote_url, privacy_mode, created_at, updated_at
             FROM projects
             ORDER BY id ASC",
        )?;
        let raw_projects: Vec<PortableProject> = stmt
            .query_map([], |r| {
                Ok(PortableProject {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    remote_url: r.get(2)?,
                    privacy_mode: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;

        let mut all_privacy: HashMap<String, String> = HashMap::new();
        let mut eligible_projects: HashMap<String, PortableProject> = HashMap::new();
        let mut projects = Vec::new();
        for mut proj in raw_projects {
            all_privacy.insert(proj.id.clone(), proj.privacy_mode.clone());
            if let Some(pid) = filter_project
                && proj.id != pid
            {
                continue;
            }
            if !is_project_export_allowed(&proj.privacy_mode, opts.include_local_only) {
                if filter_project == Some(proj.id.as_str()) {
                    anyhow::bail!(
                        "Project '{}' has privacy_mode '{}' and cannot be exported",
                        proj.id,
                        proj.privacy_mode
                    );
                }
                continue;
            }
            proj.remote_url = opt_normalized_remote(proj.remote_url.as_deref());
            proj.privacy_mode = normalize_privacy_mode(&proj.privacy_mode).to_string();
            eligible_projects.insert(proj.id.clone(), proj.clone());
            projects.push(proj);
        }
        if let Some(pid) = filter_project
            && !all_privacy.contains_key(pid)
        {
            anyhow::bail!("Project '{pid}' not found");
        }

        let mut mem_stmt = conn.prepare(
            "SELECT id, scope, project_id, source_client, memory_type, title, summary, content,
                    files_json, tags_json, status, superseded_by, created_at, updated_at, deleted_at
             FROM memories
             ORDER BY id ASC",
        )?;
        let mut memories = Vec::new();
        let mut exported_active_ids = HashSet::new();
        let rows = mem_stmt.query_map([], |r| {
            let files_json: String = r.get(8)?;
            let tags_json: String = r.get(9)?;
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                files_json,
                tags_json,
                r.get::<_, String>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, String>(13)?,
                r.get::<_, Option<String>>(14)?,
            ))
        })?;
        for row in rows {
            let (
                id,
                raw_scope,
                project_id,
                raw_client,
                raw_type,
                title,
                summary,
                content,
                files_json,
                tags_json,
                raw_status,
                superseded_by,
                created_at,
                updated_at,
                deleted_at,
            ) = row?;

            let status = normalize_status(Some(&raw_status)).to_string();
            if status == "deleted" && !opts.include_tombstones {
                continue;
            }
            let scope = normalize_scope(Some(&raw_scope), project_id.as_deref()).to_string();
            if let Some(pid) = filter_project
                && (scope != "project" || project_id.as_deref() != Some(pid))
            {
                continue;
            }
            let project_remote_url = if scope == "project" {
                let Some(pid) = project_id.as_deref() else {
                    continue;
                };
                if let Some(proj) = eligible_projects.get(pid) {
                    proj.remote_url.clone()
                } else if all_privacy.contains_key(pid) {
                    // Excluded by privacy gate
                    continue;
                } else {
                    None
                }
            } else {
                None
            };

            let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
            let tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();

            let clean_mem = if status == "deleted" {
                PortableMemory {
                    id: id.clone(),
                    scope,
                    project_id,
                    project_remote_url,
                    session_id: None,
                    source_client: normalize_client(Some(&raw_client)),
                    memory_type: normalize_memory_type(&raw_type).to_string(),
                    title: String::new(),
                    summary: String::new(),
                    content: String::new(),
                    files: Vec::new(),
                    tags: Vec::new(),
                    status: "deleted".into(),
                    superseded_by: None,
                    created_at,
                    updated_at: updated_at.clone(),
                    deleted_at: deleted_at.or(Some(updated_at)),
                }
            } else {
                exported_active_ids.insert(id.clone());
                PortableMemory {
                    id,
                    scope,
                    project_id,
                    project_remote_url,
                    session_id: None,
                    source_client: normalize_client(Some(&raw_client)),
                    memory_type: normalize_memory_type(&raw_type).to_string(),
                    title: scrub_and_truncate(&title, 200),
                    summary: scrub_and_truncate(&summary, 500),
                    content: scrub_and_truncate(&content, 16_000),
                    files: files
                        .into_iter()
                        .map(|f| redact_secrets(&f))
                        .take(50)
                        .collect(),
                    tags: tags
                        .into_iter()
                        .map(|t| redact_secrets(&t).to_ascii_lowercase())
                        .take(30)
                        .collect(),
                    status,
                    superseded_by,
                    created_at,
                    updated_at,
                    deleted_at: None,
                }
            };
            memories.push(clean_mem);
        }

        let mut recall_stats = Vec::new();
        if opts.include_recall_stats && !exported_active_ids.is_empty() {
            let mut rs_stmt = conn.prepare(
                "SELECT memory_id, recall_count, last_recalled_at, clients_json
                 FROM memory_recall_stats
                 ORDER BY memory_id ASC",
            )?;
            let rs_rows = rs_stmt.query_map([], |r| {
                let clients_json: String = r.get(3)?;
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    clients_json,
                ))
            })?;
            for row in rs_rows {
                let (memory_id, recall_count, last_recalled_at, clients_json) = row?;
                if !exported_active_ids.contains(&memory_id) {
                    continue;
                }
                let parsed: Vec<String> = serde_json::from_str(&clients_json).unwrap_or_default();
                let mut seen = HashSet::new();
                let mut clients = Vec::new();
                for c in parsed {
                    let norm = normalize_client(Some(&c));
                    if seen.insert(norm.clone()) {
                        clients.push(norm);
                    }
                }
                clients.truncate(8);
                recall_stats.push(PortableRecallStat {
                    memory_id,
                    recall_count,
                    last_recalled_at,
                    clients,
                });
            }
        }

        Ok(PortableBundle {
            schema_version: PORTABLE_SCHEMA_VERSION,
            exporter: "0x1-memory".into(),
            exporter_version: env!("CARGO_PKG_VERSION").into(),
            exported_at: Utc::now().to_rfc3339(),
            projects,
            memories,
            recall_stats,
        })
    })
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
    let preview = db.with_conn(|conn| run_import_tx(conn, bundle, &opts.remap_projects, false))?;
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
        > 0;

    let backup_path = if opts.create_safety_backup && would_mutate {
        let res = create_backup(db, backups_dir, None, &opts.backup_kind, 10)?;
        Some(res.backup.path)
    } else {
        None
    };

    let mut report = if would_mutate {
        db.with_conn(|conn| run_import_tx(conn, bundle, &opts.remap_projects, true))?
    } else {
        preview
    };
    report.dry_run = false;
    report.backup_path = backup_path;
    report.embeddings_queued_hint = db.count_missing_embeddings(false)?;
    Ok(report)
}

fn compare_timestamps(incoming: &str, local: &str) -> Ordering {
    match (
        DateTime::parse_from_rfc3339(incoming.trim()),
        DateTime::parse_from_rfc3339(local.trim()),
    ) {
        (Ok(a), Ok(b)) => a.with_timezone(&Utc).cmp(&b.with_timezone(&Utc)),
        _ => incoming.cmp(local),
    }
}

fn status_precedence(status: &str) -> u8 {
    match status {
        "deleted" => 5,
        "superseded" => 4,
        "archived" => 3,
        "pinned" => 2,
        _ => 1,
    }
}

#[derive(Serialize)]
struct MemoryDigestInput<'a> {
    scope: &'a str,
    project_id: Option<&'a str>,
    memory_type: &'a str,
    title: &'a str,
    summary: &'a str,
    content: &'a str,
    files: &'a [String],
    tags: &'a [String],
    status: &'a str,
    superseded_by: Option<&'a str>,
}

fn memory_digest_hex(input: &MemoryDigestInput<'_>) -> String {
    let payload = serde_json::to_string(input).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(payload.as_bytes());
    format!("{:x}", hasher.finalize())
}

struct ExistingMemoryRow {
    rowid: i64,
    scope: String,
    project_id: Option<String>,
    memory_type: String,
    title: String,
    summary: String,
    content: String,
    files: Vec<String>,
    tags: Vec<String>,
    status: String,
    superseded_by: Option<String>,
    updated_at: String,
}

fn run_import_tx(
    conn: &Connection,
    bundle: &PortableBundle,
    remap_projects: &HashMap<String, String>,
    commit: bool,
) -> Result<ImportReport> {
    let tx = conn.unchecked_transaction()?;
    let mut report = ImportReport {
        dry_run: !commit,
        ..Default::default()
    };

    // Index existing local projects by id and normalized remote_url.
    let mut local_by_id: HashMap<String, (String, Option<String>)> = HashMap::new();
    let mut local_by_remote: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = tx.prepare("SELECT id, name, remote_url FROM projects")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?;
        for row in rows {
            let (id, name, remote_url) = row?;
            let norm = opt_normalized_remote(remote_url.as_deref());
            if let Some(ref rem) = norm {
                local_by_remote
                    .entry(rem.clone())
                    .or_insert_with(|| id.clone());
            }
            local_by_id.insert(id, (name, norm));
        }
    }

    for target_id in remap_projects.values() {
        if !local_by_id.contains_key(target_id) {
            anyhow::bail!("Remap target project '{target_id}' does not exist locally");
        }
    }

    let mut id_map: HashMap<String, String> = HashMap::new();
    let mut seen_unmapped: HashSet<String> = HashSet::new();

    for proj in &bundle.projects {
        if let Some(target_id) = remap_projects.get(&proj.id) {
            id_map.insert(proj.id.clone(), target_id.clone());
            report.projects_matched += 1;
            continue;
        }
        let norm_remote = opt_normalized_remote(proj.remote_url.as_deref());
        let matched = norm_remote
            .as_ref()
            .and_then(|r| local_by_remote.get(r).cloned())
            .or_else(|| {
                if local_by_id.contains_key(&proj.id) {
                    Some(proj.id.clone())
                } else {
                    None
                }
            });
        if let Some(local_id) = matched {
            if let Some(ref rem) = norm_remote
                && let Some((_, local_rem)) = local_by_id.get(&local_id)
                && local_rem.is_none()
            {
                tx.execute(
                    "UPDATE projects SET remote_url = ?2 WHERE id = ?1",
                    params![local_id, rem],
                )?;
                if let Some((name, _)) = local_by_id.get(&local_id).cloned() {
                    local_by_id.insert(local_id.clone(), (name, Some(rem.clone())));
                }
                local_by_remote
                    .entry(rem.clone())
                    .or_insert_with(|| local_id.clone());
                report.projects_updated_remote += 1;
            }
            id_map.insert(proj.id.clone(), local_id);
            report.projects_matched += 1;
        } else {
            let privacy = normalize_privacy_mode(&proj.privacy_mode);
            tx.execute(
                "INSERT INTO projects(id, name, remote_url, root_paths_json, privacy_mode, created_at, updated_at)
                 VALUES (?1, ?2, ?3, '[]', ?4, ?5, ?6)",
                params![
                    proj.id,
                    proj.name,
                    norm_remote,
                    privacy,
                    proj.created_at,
                    proj.updated_at
                ],
            )?;
            if let Some(ref rem) = norm_remote {
                local_by_remote
                    .entry(rem.clone())
                    .or_insert_with(|| proj.id.clone());
            } else if seen_unmapped.insert(proj.id.clone()) {
                report
                    .unmapped_local_projects
                    .push(format!("{} ({})", proj.name, proj.id));
            }
            local_by_id.insert(proj.id.clone(), (proj.name.clone(), norm_remote));
            id_map.insert(proj.id.clone(), proj.id.clone());
            report.projects_created += 1;
        }
    }

    let mut select_stmt = tx.prepare(
        "SELECT rowid, scope, project_id, memory_type, title, summary, content,
                files_json, tags_json, status, superseded_by, updated_at
         FROM memories WHERE id = ?1",
    )?;
    let mut touched_deleted_ids = HashSet::new();

    let now_fallback = Utc::now().to_rfc3339();
    for mem in &bundle.memories {
        let created_at = if mem.created_at.trim().is_empty() {
            now_fallback.clone()
        } else {
            mem.created_at.clone()
        };
        let updated_at = if mem.updated_at.trim().is_empty() {
            created_at.clone()
        } else {
            mem.updated_at.clone()
        };
        let norm_status = normalize_status(Some(&mem.status)).to_string();
        let norm_client = normalize_client(Some(&mem.source_client));
        let norm_type = normalize_memory_type(&mem.memory_type).to_string();

        // Map incoming project_id (or fall back via project_remote_url / placeholder).
        let mapped_project_id = if mem.scope == "global" {
            None
        } else if let Some(orig_pid) = mem.project_id.as_deref() {
            if let Some(mapped) = id_map
                .get(orig_pid)
                .or_else(|| remap_projects.get(orig_pid))
            {
                Some(mapped.clone())
            } else {
                let norm_rem = opt_normalized_remote(mem.project_remote_url.as_deref());
                if let Some(local_id) = norm_rem
                    .as_ref()
                    .and_then(|r| local_by_remote.get(r).cloned())
                    .or_else(|| {
                        local_by_id
                            .contains_key(orig_pid)
                            .then(|| orig_pid.to_string())
                    })
                {
                    id_map.insert(orig_pid.to_string(), local_id.clone());
                    Some(local_id)
                } else {
                    let placeholder_name = norm_rem
                        .as_deref()
                        .and_then(|r| r.rsplit('/').next())
                        .unwrap_or(orig_pid)
                        .to_string();
                    let now = Utc::now().to_rfc3339();
                    tx.execute(
                        "INSERT INTO projects(id, name, remote_url, root_paths_json, privacy_mode, created_at, updated_at)
                         VALUES (?1, ?2, ?3, '[]', 'full', ?4, ?4)",
                        params![orig_pid, placeholder_name, norm_rem, now],
                    )?;
                    if let Some(ref rem) = norm_rem {
                        local_by_remote
                            .entry(rem.clone())
                            .or_insert_with(|| orig_pid.to_string());
                    } else if seen_unmapped.insert(orig_pid.to_string()) {
                        report
                            .unmapped_local_projects
                            .push(format!("{placeholder_name} ({orig_pid})"));
                    }
                    local_by_id.insert(orig_pid.to_string(), (placeholder_name, norm_rem));
                    id_map.insert(orig_pid.to_string(), orig_pid.to_string());
                    report.projects_created += 1;
                    Some(orig_pid.to_string())
                }
            }
        } else {
            None
        };

        let mut scope = normalize_scope(Some(&mem.scope), mapped_project_id.as_deref()).to_string();
        let project_id = if scope == "global" || mapped_project_id.is_none() {
            scope = "global".into();
            None
        } else {
            mapped_project_id
        };

        let (title, summary, content, files, tags, superseded_by, deleted_at) =
            if norm_status == "deleted" {
                (
                    String::new(),
                    String::new(),
                    String::new(),
                    Vec::new(),
                    Vec::new(),
                    None,
                    mem.deleted_at
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| Some(updated_at.clone())),
                )
            } else {
                (
                    scrub_and_truncate(&mem.title, 200),
                    scrub_and_truncate(&mem.summary, 500),
                    scrub_and_truncate(&mem.content, 16_000),
                    mem.files
                        .iter()
                        .map(|f| redact_secrets(f))
                        .take(50)
                        .collect(),
                    mem.tags
                        .iter()
                        .map(|t| redact_secrets(t).to_ascii_lowercase())
                        .take(30)
                        .collect(),
                    mem.superseded_by.clone().filter(|s| !s.trim().is_empty()),
                    None,
                )
            };

        if norm_status == "deleted" {
            touched_deleted_ids.insert(mem.id.clone());
        }

        let files_json = serde_json::to_string(&files)?;
        let tags_json = serde_json::to_string(&tags)?;

        let existing = select_stmt
            .query_row(params![mem.id], |r| {
                let fj: String = r.get(7)?;
                let tj: String = r.get(8)?;
                Ok(ExistingMemoryRow {
                    rowid: r.get(0)?,
                    scope: r.get(1)?,
                    project_id: r.get(2)?,
                    memory_type: r.get(3)?,
                    title: r.get(4)?,
                    summary: r.get(5)?,
                    content: r.get(6)?,
                    files: serde_json::from_str(&fj).unwrap_or_default(),
                    tags: serde_json::from_str(&tj).unwrap_or_default(),
                    status: r.get(9)?,
                    superseded_by: r.get(10)?,
                    updated_at: r.get(11)?,
                })
            })
            .optional()?;

        match existing {
            None => {
                tx.execute(
                    "INSERT INTO memories(id, scope, project_id, session_id, source_client, memory_type,
                                          title, summary, content, files_json, tags_json, status,
                                          superseded_by, created_at, updated_at, deleted_at)
                     VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                    params![
                        mem.id,
                        scope,
                        project_id,
                        norm_client,
                        norm_type,
                        title,
                        summary,
                        content,
                        files_json,
                        tags_json,
                        norm_status,
                        superseded_by,
                        created_at,
                        updated_at,
                        deleted_at,
                    ],
                )?;
                if norm_status == "deleted" {
                    report.memories_tombstoned += 1;
                } else {
                    report.memories_inserted += 1;
                }
            }
            Some(loc) => {
                let inc_digest = memory_digest_hex(&MemoryDigestInput {
                    scope: &scope,
                    project_id: project_id.as_deref(),
                    memory_type: &norm_type,
                    title: &title,
                    summary: &summary,
                    content: &content,
                    files: &files,
                    tags: &tags,
                    status: &norm_status,
                    superseded_by: superseded_by.as_deref(),
                });
                let loc_digest = memory_digest_hex(&MemoryDigestInput {
                    scope: &loc.scope,
                    project_id: loc.project_id.as_deref(),
                    memory_type: &loc.memory_type,
                    title: &loc.title,
                    summary: &loc.summary,
                    content: &loc.content,
                    files: &loc.files,
                    tags: &loc.tags,
                    status: &loc.status,
                    superseded_by: loc.superseded_by.as_deref(),
                });
                if inc_digest == loc_digest {
                    continue;
                }

                let time_cmp = compare_timestamps(&updated_at, &loc.updated_at);
                let incoming_wins = match time_cmp {
                    Ordering::Greater => true,
                    Ordering::Less => false,
                    Ordering::Equal => {
                        let p_inc = status_precedence(&norm_status);
                        let p_loc = status_precedence(&loc.status);
                        match p_inc.cmp(&p_loc) {
                            Ordering::Greater => true,
                            Ordering::Less => false,
                            Ordering::Equal => inc_digest > loc_digest,
                        }
                    }
                };
                if !incoming_wins {
                    report.memories_skipped_older += 1;
                    continue;
                }

                let text_changed =
                    loc.title != title || loc.summary != summary || loc.content != content;
                let drops_vector = text_changed
                    || matches!(norm_status.as_str(), "deleted" | "archived" | "superseded");
                tx.execute(
                    "UPDATE memories
                     SET scope = ?2, project_id = ?3, session_id = NULL, source_client = ?4,
                         memory_type = ?5, title = ?6, summary = ?7, content = ?8,
                         files_json = ?9, tags_json = ?10, status = ?11, superseded_by = ?12,
                         updated_at = ?13, deleted_at = ?14
                     WHERE id = ?1",
                    params![
                        mem.id,
                        scope,
                        project_id,
                        norm_client,
                        norm_type,
                        title,
                        summary,
                        content,
                        files_json,
                        tags_json,
                        norm_status,
                        superseded_by,
                        updated_at,
                        deleted_at,
                    ],
                )?;
                if drops_vector {
                    tx.execute(
                        "DELETE FROM memories_vec WHERE memory_rowid = ?1",
                        params![loc.rowid],
                    )?;
                }
                if norm_status == "deleted" {
                    tx.execute(
                        "DELETE FROM memory_recall_stats WHERE memory_id = ?1",
                        params![mem.id],
                    )?;
                    report.memories_tombstoned += 1;
                } else {
                    report.memories_updated += 1;
                }
            }
        }
    }
    drop(select_stmt);

    // Monotonic merge for recall stats.
    for rs in &bundle.recall_stats {
        if touched_deleted_ids.contains(&rs.memory_id) {
            continue;
        }
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM memories WHERE id = ?1",
                params![rs.memory_id],
                |r| r.get(0),
            )
            .optional()?;
        if status.as_deref().is_none_or(|s| s == "deleted") {
            continue;
        }
        let existing: Option<(i64, Option<String>, String)> = tx
            .query_row(
                "SELECT recall_count, last_recalled_at, clients_json
                 FROM memory_recall_stats WHERE memory_id = ?1",
                params![rs.memory_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        let mut merged_clients = Vec::new();
        let mut seen = HashSet::new();
        for c in &rs.clients {
            let norm = normalize_client(Some(c));
            if seen.insert(norm.clone()) {
                merged_clients.push(norm);
            }
        }
        match existing {
            Some((loc_count, loc_at, loc_clients_json)) => {
                let loc_clients: Vec<String> =
                    serde_json::from_str(&loc_clients_json).unwrap_or_default();
                for c in loc_clients {
                    let norm = normalize_client(Some(&c));
                    if seen.insert(norm.clone()) {
                        merged_clients.push(norm);
                    }
                }
                merged_clients.truncate(8);
                let new_count = loc_count.max(rs.recall_count);
                let new_at = match (loc_at.as_deref(), rs.last_recalled_at.as_deref()) {
                    (Some(a), Some(b)) => {
                        if compare_timestamps(a, b) == Ordering::Greater {
                            Some(a.to_string())
                        } else {
                            Some(b.to_string())
                        }
                    }
                    (Some(a), None) => Some(a.to_string()),
                    (None, Some(b)) => Some(b.to_string()),
                    (None, None) => None,
                };
                let updated_json = serde_json::to_string(&merged_clients)?;
                if new_count != loc_count || new_at != loc_at || updated_json != loc_clients_json {
                    tx.execute(
                        "UPDATE memory_recall_stats
                         SET recall_count = ?2, last_recalled_at = ?3, clients_json = ?4
                         WHERE memory_id = ?1",
                        params![rs.memory_id, new_count, new_at, updated_json],
                    )?;
                    report.recall_stats_merged += 1;
                }
            }
            None => {
                merged_clients.truncate(8);
                let clients_json = serde_json::to_string(&merged_clients)?;
                tx.execute(
                    "INSERT INTO memory_recall_stats(memory_id, recall_count, last_recalled_at, clients_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![rs.memory_id, rs.recall_count, rs.last_recalled_at, clients_json],
                )?;
                report.recall_stats_merged += 1;
            }
        }
    }

    if commit {
        tx.commit()?;
    }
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
