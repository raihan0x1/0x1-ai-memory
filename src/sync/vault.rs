use super::crypto::{
    digest_tag, ensure_key_outside_vault, ensure_owner_only_dir, load_age_identity,
};
use super::{VaultManifest, VaultVerifyReport};
use crate::backup::{
    PORTABLE_SCHEMA_VERSION, PortableBundle, PortableMemory, PortableProject, PortableRecallStat,
    is_safe_record_id, validate_bundle,
};
use crate::config::{write_atomic_bytes, write_atomic_file};
use crate::scrub::redact_secrets;
use anyhow::{Context, Result};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

fn rel_project_path(proj_id: &str, encrypted: bool) -> Result<String> {
    if !is_safe_record_id(proj_id) {
        anyhow::bail!("Unsafe project id '{proj_id}'");
    }
    let ext = if encrypted { "json.age" } else { "json" };
    Ok(format!("projects/{proj_id}.{ext}"))
}

fn has_unredacted_secret(m: &PortableMemory) -> bool {
    [&m.title, &m.summary, &m.content]
        .into_iter()
        .chain(&m.files)
        .chain(&m.tags)
        .chain(m.corrections.iter().flat_map(|c| [&c.quote, &c.now]))
        .any(|text| redact_secrets(text) != *text)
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

pub(super) fn collect_vault_record_files(
    dir: &Path,
    base: &Path,
    out: &mut Vec<PathBuf>,
) -> Result<()> {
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

pub(super) fn inspect_vault_delta_dry_run(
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

pub(super) fn vault_has_encrypted_content(vault_dir: &Path) -> bool {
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

pub(super) fn materialize_vault_sync(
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

pub(super) fn read_vault_bundle_sync(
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
                if has_unredacted_secret(&m) {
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
