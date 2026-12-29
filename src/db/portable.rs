#![deny(clippy::string_slice)]

use super::MemoryDb;
use super::replacements::{clean_corrections, drop_stale_corrections_locked, parse_corrections};
use crate::backup::{
    ExportOptions, ImportReport, PORTABLE_SCHEMA_VERSION, PortableBundle, PortableMemory,
    PortableProject, PortableRecallStat, is_project_export_allowed, opt_normalized_remote,
};
use crate::models::{
    normalize_client, normalize_memory_type, normalize_privacy_mode, normalize_scope,
    normalize_status,
};
use crate::scrub::{redact_secrets, scrub_and_truncate};
use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

impl MemoryDb {
    pub(crate) fn export_portable_bundle_tx(&self, opts: &ExportOptions) -> Result<PortableBundle> {
        let conn = self.conn.lock().unwrap();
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
                    files_json, tags_json, status, superseded_by, created_at, updated_at, deleted_at,
                    corrections_json, corrected_at, stale_at, stale_reason
             FROM memories
             ORDER BY id ASC",
        )?;
        // A correction quotes its source memory, so it follows that memory's privacy.
        let private_sources: HashSet<String> = conn
            .prepare("SELECT id, project_id FROM memories WHERE project_id IS NOT NULL")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|(_, pid)| {
                all_privacy
                    .get(pid)
                    .is_some_and(|mode| !is_project_export_allowed(mode, opts.include_local_only))
            })
            .map(|(id, _)| id)
            .collect();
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
                r.get::<_, String>(15)?,
                r.get::<_, Option<String>>(16)?,
                r.get::<_, Option<String>>(17)?,
                r.get::<_, Option<String>>(18)?,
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
                corrections_json,
                corrected_at,
                stale_at,
                stale_reason,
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
                    stale_at: None,
                    stale_reason: None,
                    corrections: Vec::new(),
                    corrected_at: None,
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
                    stale_at: stale_at.filter(|s| !s.trim().is_empty()),
                    stale_reason: stale_reason
                        .map(|s| scrub_and_truncate(&s, 500))
                        .filter(|s| !s.is_empty()),
                    corrections: clean_corrections(parse_corrections(&corrections_json))
                        .into_iter()
                        .filter(|c| !private_sources.contains(&c.by_memory_id))
                        .collect(),
                    corrected_at,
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
    }

    pub(crate) fn apply_portable_import_tx(
        &self,
        bundle: &PortableBundle,
        remap_projects: &HashMap<String, String>,
        commit: bool,
    ) -> Result<ImportReport> {
        let conn = self.conn.lock().unwrap();
        run_import_tx(&conn, bundle, remap_projects, commit)
    }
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
        "deleted" => 6,
        "superseded" => 5,
        "archived" => 4,
        "stale" => 3,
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
    stale_at: Option<&'a str>,
    stale_reason: Option<&'a str>,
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
    stale_at: Option<String>,
    stale_reason: Option<String>,
    updated_at: String,
}

/// Corrections carry their own timestamp: they must not refresh `updated_at`, which would make an
/// outdated memory rank as recent, so they cannot ride on the row's last-write-wins merge.
fn merge_corrections(
    conn: &Connection,
    bundle: &PortableBundle,
    report: &mut ImportReport,
) -> Result<()> {
    for mem in &bundle.memories {
        let Some(incoming_at) = mem.corrected_at.as_deref() else {
            continue;
        };
        let local: Option<(Option<String>, String)> = conn
            .query_row(
                "SELECT corrected_at, corrections_json FROM memories
                 WHERE id = ?1 AND status != 'deleted'",
                params![mem.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((local_at, local_json)) = local else {
            continue;
        };
        if local_at
            .as_deref()
            .is_some_and(|at| compare_timestamps(incoming_at, at) != Ordering::Greater)
        {
            continue;
        }
        let merged = serde_json::to_string(&clean_corrections(mem.corrections.clone()))?;
        conn.execute(
            "UPDATE memories SET corrections_json = ?2, corrected_at = ?3 WHERE id = ?1",
            params![mem.id, merged, incoming_at],
        )?;
        if merged != local_json {
            report.corrections_merged += 1;
        }
    }
    Ok(())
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
                files_json, tags_json, status, superseded_by, updated_at, stale_at, stale_reason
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

        let (
            title,
            summary,
            content,
            files,
            tags,
            superseded_by,
            deleted_at,
            stale_at,
            stale_reason,
        ) = if norm_status == "deleted" {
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
                None,
                None,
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
                mem.stale_at
                    .as_deref()
                    .map(|s| scrub_and_truncate(s.trim(), 100))
                    .filter(|s| !s.is_empty()),
                mem.stale_reason
                    .as_deref()
                    .map(|s| scrub_and_truncate(s.trim(), 500))
                    .filter(|s| !s.is_empty()),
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
                    stale_at: r.get(12)?,
                    stale_reason: r.get(13)?,
                })
            })
            .optional()?;

        match existing {
            None => {
                tx.execute(
                    "INSERT INTO memories(id, scope, project_id, session_id, source_client, memory_type,
                                          title, summary, content, files_json, tags_json, status,
                                          superseded_by, created_at, updated_at, deleted_at,
                                          stale_at, stale_reason)
                     VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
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
                        stale_at,
                        stale_reason,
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
                    stale_at: stale_at.as_deref(),
                    stale_reason: stale_reason.as_deref(),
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
                    stale_at: loc.stale_at.as_deref(),
                    stale_reason: loc.stale_reason.as_deref(),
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
                    || matches!(
                        norm_status.as_str(),
                        "deleted" | "archived" | "superseded" | "stale"
                    );
                tx.execute(
                    "UPDATE memories
                     SET scope = ?2, project_id = ?3, session_id = NULL, source_client = ?4,
                         memory_type = ?5, title = ?6, summary = ?7, content = ?8,
                         files_json = ?9, tags_json = ?10, status = ?11, superseded_by = ?12,
                         updated_at = ?13, deleted_at = ?14, stale_at = ?15, stale_reason = ?16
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
                        stale_at,
                        stale_reason,
                    ],
                )?;
                if drops_vector {
                    tx.execute(
                        "DELETE FROM memories_vec WHERE memory_rowid = ?1",
                        params![loc.rowid],
                    )?;
                    tx.execute(
                        "DELETE FROM memory_embeddings_meta WHERE memory_rowid = ?1",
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
    merge_corrections(&tx, bundle, &mut report)?;
    drop_stale_corrections_locked(&tx, &now_fallback)?;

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
