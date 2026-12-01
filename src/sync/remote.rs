use super::RemoteVisibility;
use super::crypto::ensure_owner_only_dir;
use anyhow::{Context, Result};
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

const GITHUB_API_BASE: &str = "https://api.github.com";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Port abstracting remote repository validation and Git transport operations for VaultSync.
pub trait GitRemotePort: Send + Sync {
    fn validate_remote<'a>(
        &'a self,
        remote_url: &'a str,
    ) -> BoxFuture<'a, Result<RemoteVisibility>>;

    fn run_git<'a>(
        &'a self,
        cwd: &'a Path,
        args: &'a [&'a str],
    ) -> BoxFuture<'a, Result<(bool, String, String)>>;
}

/// Default production `GitRemotePort` backed by the `git` CLI and GitHub visibility API.
#[derive(Debug, Default, Clone, Copy)]
pub struct GitCliRemote;

impl GitRemotePort for GitCliRemote {
    fn validate_remote<'a>(
        &'a self,
        remote_url: &'a str,
    ) -> BoxFuture<'a, Result<RemoteVisibility>> {
        Box::pin(validate_sync_remote(remote_url))
    }

    fn run_git<'a>(
        &'a self,
        cwd: &'a Path,
        args: &'a [&'a str],
    ) -> BoxFuture<'a, Result<(bool, String, String)>> {
        Box::pin(exec_git(cwd, args))
    }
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

async fn exec_git(cwd: &Path, args: &[&str]) -> Result<(bool, String, String)> {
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

async fn ensure_git_identity(remote: &dyn GitRemotePort, vault_dir: &Path) -> Result<()> {
    let (ok, out, _) = remote
        .run_git(vault_dir, &["config", "--get", "user.name"])
        .await?;
    if !ok || out.trim().is_empty() {
        let _ = remote
            .run_git(vault_dir, &["config", "user.name", "0x1-memory"])
            .await?;
    }
    let (ok, out, _) = remote
        .run_git(vault_dir, &["config", "--get", "user.email"])
        .await?;
    if !ok || out.trim().is_empty() {
        let _ = remote
            .run_git(
                vault_dir,
                &["config", "user.email", "sync@0x1-memory.local"],
            )
            .await?;
    }
    Ok(())
}

pub(super) async fn ensure_git_repo_configured(
    remote: &dyn GitRemotePort,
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
        let (init_ok, _, init_err) = remote.run_git(vault_dir, &["init", "-b", branch]).await?;
        if !init_ok {
            let (fallback_ok, _, fallback_err) = remote.run_git(vault_dir, &["init"]).await?;
            if !fallback_ok {
                anyhow::bail!("git init failed: {init_err} / {fallback_err}");
            }
            let head_ref = format!("refs/heads/{branch}");
            let _ = remote
                .run_git(vault_dir, &["symbolic-ref", "HEAD", &head_ref])
                .await;
        }
    }

    ensure_git_identity(remote, vault_dir).await?;
    if !remote_url.trim().is_empty() {
        let (has_origin, current_origin, _) = remote
            .run_git(vault_dir, &["remote", "get-url", "origin"])
            .await?;
        if has_origin {
            if current_origin.trim() != remote_url.trim() {
                let (ok, _, err) = remote
                    .run_git(
                        vault_dir,
                        &["remote", "set-url", "origin", remote_url.trim()],
                    )
                    .await?;
                if !ok {
                    anyhow::bail!("git remote set-url failed: {err}");
                }
            }
        } else {
            let (ok, _, err) = remote
                .run_git(vault_dir, &["remote", "add", "origin", remote_url.trim()])
                .await?;
            if !ok {
                anyhow::bail!("git remote add failed: {err}");
            }
        }
    }
    Ok(())
}

pub(super) async fn remote_has_branch(
    remote: &dyn GitRemotePort,
    vault_dir: &Path,
    branch: &str,
) -> Result<bool> {
    let ref_name = format!("refs/heads/{branch}");
    let (ok, out, err) = remote
        .run_git(vault_dir, &["ls-remote", "--heads", "origin", &ref_name])
        .await?;
    if !ok {
        anyhow::bail!("git ls-remote origin failed: {}", err.trim());
    }
    Ok(!out.trim().is_empty())
}
