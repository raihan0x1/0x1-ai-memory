use super::GeneratedAgeKey;
use crate::config::write_atomic_bytes;
use age::secrecy::ExposeSecret;
use anyhow::{Context, Result};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};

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

pub(super) fn ensure_owner_only_dir(dir: &Path) -> Result<()> {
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

pub(super) fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    format!("{:x}", hasher.finalize())
}

pub(super) fn digest_tag(encrypted: bool, recipient: Option<&str>, plain_bytes: &[u8]) -> String {
    let sha = sha256_hex(plain_bytes);
    if encrypted {
        format!("enc:{}:{sha}", recipient.unwrap_or(""))
    } else {
        format!("plain:{sha}")
    }
}
