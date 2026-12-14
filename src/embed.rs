use crate::config::{EMBEDDING_DIM, ProviderHttp, Settings};
use crate::db::{MemoryDb, UsageRecord};
use crate::scrub::redact_secrets;
use anyhow::{Context, Result};
use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};
use serde_json::json;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const QUERY_CACHE_CAP: usize = 64;
type QueryEmbedCache = Arc<Mutex<VecDeque<(String, Vec<f32>)>>>;

#[derive(Debug, Clone)]
pub enum LocalModelState {
    Idle,
    Loading,
    Ready,
    Failed(String),
}

/// Embedded vector tagged with the resolved model signature that produced it.
#[derive(Debug, Clone, PartialEq)]
pub struct EmbeddingVector {
    pub values: Vec<f32>,
    pub model_sig: String,
}

/// Returns the canonical embedding model signature (`<mode>:<model>:<dim>`) for active
/// indexing, or `None` when `embedding_mode == "fts_only"`.
pub fn active_embedding_signature(settings: &Settings) -> Option<String> {
    let mode = settings.embedding_mode.trim();
    match mode {
        "fts_only" => None,
        "api" => {
            let model =
                if settings.provider == "gemini" && !settings.has_custom_embedding_endpoint() {
                    resolve_gemini_embedding_model(&settings.embedding_model)
                } else {
                    resolve_openai_embedding_model(&settings.embedding_model)
                };
            Some(format!("api:{model}:{EMBEDDING_DIM}"))
        }
        _ => {
            let model = settings.embedding_model.trim();
            let resolved = if model.is_empty() {
                "all-MiniLM-L6-v2"
            } else {
                model
            };
            Some(format!("local_onnx:{resolved}:{EMBEDDING_DIM}"))
        }
    }
}

/// Formats a memory's searchable fields into a single string for embedding generation.
pub fn memory_embed_text(
    project_name: Option<&str>,
    title: &str,
    summary: &str,
    content: &str,
    tags: &[String],
    files: &[String],
) -> String {
    let proj = project_name.map(str::trim).filter(|s| !s.is_empty());
    let mut out = match proj {
        Some(name) => format!("[{name}] {title}\n{summary}\n{content}"),
        None => format!("{title}\n{summary}\n{content}"),
    };
    let clean_tags: Vec<&str> = tags
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !clean_tags.is_empty() {
        out.push_str("\ntags: ");
        out.push_str(&clean_tags.join(", "));
    }
    let clean_files: Vec<&str> = files
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if !clean_files.is_empty() {
        out.push_str("\nfiles: ");
        out.push_str(&clean_files.join(", "));
    }
    out
}

/// Pluggable embedder supporting lazy local ONNX (zero Python/Chroma), API embeddings, or FTS-only.
#[derive(Clone)]
pub struct Embedder {
    models_dir: PathBuf,
    local_model: Arc<Mutex<Option<TextEmbedding>>>,
    local_state: Arc<Mutex<LocalModelState>>,
    http: ProviderHttp,
    query_cache: QueryEmbedCache,
}

impl Embedder {
    pub fn new(models_dir: PathBuf) -> Self {
        Self {
            models_dir,
            local_model: Arc::new(Mutex::new(None)),
            local_state: Arc::new(Mutex::new(LocalModelState::Idle)),
            http: ProviderHttp::new(std::time::Duration::from_secs(15)),
            query_cache: Arc::new(Mutex::new(VecDeque::with_capacity(QUERY_CACHE_CAP))),
        }
    }

    /// Triggers background download/load of the quantized 384-dim ONNX model without blocking startup.
    pub fn warm_local_async(&self) {
        if cfg!(test) || std::env::var_os("OX1_MEMORY_DISABLE_ONNX").is_some() {
            let mut state = self.local_state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(*state, LocalModelState::Idle) {
                *state = LocalModelState::Failed("disabled (offline/test mode)".into());
            }
            return;
        }
        let should_start = {
            let mut state = self.local_state.lock().unwrap_or_else(|e| e.into_inner());
            match *state {
                LocalModelState::Idle => {
                    *state = LocalModelState::Loading;
                    true
                }
                _ => false,
            }
        };
        if !should_start {
            return;
        }
        let models_dir = self.models_dir.clone();
        let local_model = self.local_model.clone();
        let local_state = self.local_state.clone();

        tokio::task::spawn_blocking(move || {
            let _ = std::fs::create_dir_all(&models_dir);
            let opts = TextInitOptions::new(EmbeddingModel::AllMiniLML6V2Q)
                .with_cache_dir(models_dir)
                .with_show_download_progress(false);
            match TextEmbedding::try_new(opts) {
                Ok(model) => {
                    *local_model.lock().unwrap_or_else(|e| e.into_inner()) = Some(model);
                    *local_state.lock().unwrap_or_else(|e| e.into_inner()) = LocalModelState::Ready;
                    tracing::info!("Local ONNX embedder ready (AllMiniLML6V2Q, 384-dim)");
                }
                Err(e) => {
                    let msg = e.to_string();
                    tracing::warn!(error = %msg, "Local ONNX embedder unavailable; falling back to FTS5");
                    *local_state.lock().unwrap_or_else(|e| e.into_inner()) =
                        LocalModelState::Failed(msg);
                }
            }
        });
    }

    pub fn status_label(&self, settings: &Settings) -> String {
        match settings.embedding_mode.as_str() {
            "fts_only" => "fts_only".into(),
            "api" => format!("api ({})", settings.embedding_model),
            _ => match &*self.local_state.lock().unwrap_or_else(|e| e.into_inner()) {
                LocalModelState::Idle => "idle (lazy local_onnx)".into(),
                LocalModelState::Loading => "loading local_onnx (~25MB)...".into(),
                LocalModelState::Ready => "ready (local_onnx 384d)".into(),
                LocalModelState::Failed(e) => format!("fts5 fallback ({})", truncate_err(e)),
            },
        }
    }

    /// Computes an embedding tagged with the active model signature used to produce it.
    pub async fn embed_for_index(
        &self,
        text: &str,
        settings: &Settings,
        db: Option<&MemoryDb>,
        allow_external_api: bool,
    ) -> Option<EmbeddingVector> {
        let model_sig = active_embedding_signature(settings)?;
        let values = self
            .embed_text(text, settings, db, allow_external_api)
            .await?;
        Some(EmbeddingVector { values, model_sig })
    }

    /// Computes a search query embedding backed by a bounded in-memory LRU cache (`QUERY_CACHE_CAP`),
    /// redacting secrets and enforcing privacy checks before cache lookup or network calls.
    pub async fn embed_query(
        &self,
        text: &str,
        settings: &Settings,
        db: Option<&MemoryDb>,
        allow_external_api: bool,
    ) -> Option<EmbeddingVector> {
        let model_sig = active_embedding_signature(settings)?;
        let scrubbed = redact_secrets(text);
        let trimmed = scrubbed.trim();
        if trimmed.is_empty() {
            return None;
        }
        if settings.embedding_mode == "api"
            && !allow_external_api
            && !settings.is_local_embedding_base_url()
        {
            tracing::info!("Skipping external API query embedding for local_only project");
            return None;
        }
        let endpoint = if settings.embedding_mode == "api" {
            settings.effective_embedding_base_url()
        } else {
            String::new()
        };
        let cache_key = format!("{model_sig}\0{endpoint}\0{trimmed}");
        if let Some(cached) = cache_get_mru(&self.query_cache, &cache_key) {
            return Some(EmbeddingVector {
                values: cached,
                model_sig,
            });
        }
        let values = self
            .embed_text(trimmed, settings, db, allow_external_api)
            .await?;
        cache_insert_mru(&self.query_cache, cache_key, values.clone());
        Some(EmbeddingVector { values, model_sig })
    }

    /// Computes a 384-dim embedding if ready/configured.
    /// Always redacts secrets FIRST, respects `local_only` privacy, and enforces daily caps + ledger on API calls.
    pub async fn embed_text(
        &self,
        text: &str,
        settings: &Settings,
        db: Option<&MemoryDb>,
        allow_external_api: bool,
    ) -> Option<Vec<f32>> {
        let scrubbed = redact_secrets(text);
        let trimmed = scrubbed.trim();
        if trimmed.is_empty() {
            return None;
        }
        match settings.embedding_mode.as_str() {
            "fts_only" => None,
            "api" => {
                if !allow_external_api && !settings.is_local_embedding_base_url() {
                    tracing::info!("Skipping external API embedding for local_only project");
                    return None;
                }
                let ledger_db = db?;
                let summary = match ledger_db.usage_summary(settings, self.status_label(settings)) {
                    Ok(summary) => summary,
                    Err(error) => {
                        tracing::warn!(%error, "API embedding skipped because usage could not be read");
                        return None;
                    }
                };
                let provider_label = settings.embedding_provider_label();
                if summary.budget_exhausted {
                    let _ = ledger_db.record_usage(&UsageRecord {
                        provider: provider_label,
                        model: &settings.embedding_model,
                        operation: "embed",
                        input_tokens: 0,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_creation_tokens: 0,
                        estimated_cost_usd: 0.0,
                        cost_known: true,
                        session_id: None,
                        status: "budget_blocked",
                        error_message: Some("Daily budget cap reached before API embedding"),
                    });
                    return None;
                }
                match self.embed_via_api(trimmed, settings).await {
                    Ok((vec, tokens, reported_cost)) => {
                        let (cost, cost_known) =
                            resolve_embedding_cost(settings, tokens, reported_cost);
                        let _ = ledger_db.record_usage(&UsageRecord {
                            provider: provider_label,
                            model: &settings.embedding_model,
                            operation: "embed",
                            input_tokens: tokens,
                            output_tokens: 0,
                            cache_read_tokens: 0,
                            cache_creation_tokens: 0,
                            estimated_cost_usd: cost,
                            cost_known,
                            session_id: None,
                            status: "ok",
                            error_message: None,
                        });
                        Some(vec)
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        let _ = ledger_db.record_usage(&UsageRecord {
                            provider: provider_label,
                            model: &settings.embedding_model,
                            operation: "embed",
                            input_tokens: 0,
                            output_tokens: 0,
                            cache_read_tokens: 0,
                            cache_creation_tokens: 0,
                            estimated_cost_usd: 0.0,
                            cost_known: true,
                            session_id: None,
                            status: "error",
                            error_message: Some(&msg),
                        });
                        tracing::warn!(error = %msg, "API embedding failed; falling back to FTS5");
                        None
                    }
                }
            }
            _ => {
                let state = self
                    .local_state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                match state {
                    LocalModelState::Idle => {
                        self.warm_local_async();
                        None
                    }
                    LocalModelState::Loading | LocalModelState::Failed(_) => None,
                    LocalModelState::Ready => {
                        let model_arc = self.local_model.clone();
                        let state_arc = self.local_state.clone();
                        let input = trimmed.chars().take(2000).collect::<String>();
                        tokio::task::spawn_blocking(move || {
                            let Ok(mut guard) = model_arc.lock() else {
                                *state_arc.lock().unwrap_or_else(|e| e.into_inner()) =
                                    LocalModelState::Failed("embedder mutex poisoned".into());
                                return None;
                            };
                            let model = guard.as_mut()?;
                            let mut res = model.embed(vec![input], None).ok()?;
                            let vec = res.pop()?;
                            if vec.len() == EMBEDDING_DIM {
                                Some(vec)
                            } else {
                                None
                            }
                        })
                        .await
                        .ok()
                        .flatten()
                    }
                }
            }
        }
    }

    async fn embed_via_api(
        &self,
        text: &str,
        settings: &Settings,
    ) -> Result<(Vec<f32>, i64, Option<f64>)> {
        let base = settings.effective_embedding_base_url();
        let input_text = text.chars().take(4000).collect::<String>();
        let est_tokens = (input_text.len() / 4).max(1) as i64;

        if settings.provider == "gemini" && !settings.has_custom_embedding_endpoint() {
            let api_key = settings
                .resolve_embedding_api_key()
                .context("Missing Gemini API key for embeddings")?;
            let model = resolve_gemini_embedding_model(&settings.embedding_model);
            let url = format!("{base}/models/{model}:embedContent");
            let body = json!({
                "model": format!("models/{model}"),
                "content": { "parts": [{ "text": input_text }] },
                "outputDimensionality": EMBEDDING_DIM
            });
            let resp = self
                .http
                .for_embedding_settings(settings)
                .post(&url)
                .header("x-goog-api-key", api_key)
                .json(&body)
                .send()
                .await
                .context("Gemini embedding HTTP request failed")?;
            if !resp.status().is_success() {
                let status = resp.status();
                anyhow::bail!("Gemini Embedding API returned HTTP {status}");
            }
            let val: serde_json::Value = resp.json().await?;
            let arr = val["embedding"]["values"]
                .as_array()
                .context("Missing embedding.values in Gemini response")?;
            let raw: Vec<f32> = arr
                .iter()
                .filter_map(|v| v.as_f64().map(|f| f as f32))
                .collect();
            let vec = fit_to_dim(&raw, EMBEDDING_DIM)
                .context("Gemini embedding response was empty or all-zero")?;
            return Ok((vec, est_tokens, None));
        }

        let url = format!("{base}/embeddings");
        let model = resolve_openai_embedding_model(&settings.embedding_model);
        let mut body = json!({
            "model": model,
            "input": input_text,
        });
        if model.contains("text-embedding-3") {
            body["dimensions"] = json!(EMBEDDING_DIM);
        }
        let mut req = self
            .http
            .for_embedding_settings(settings)
            .post(&url)
            .json(&body);
        if let Some(key) = settings.resolve_embedding_api_key() {
            req = req.bearer_auth(key);
        }
        let resp = req.send().await.context("Embedding HTTP request failed")?;
        if !resp.status().is_success() {
            let status = resp.status();
            anyhow::bail!("Embedding API returned HTTP {status}");
        }
        let val: serde_json::Value = resp.json().await?;
        let arr = val["data"][0]["embedding"]
            .as_array()
            .context("Missing data[0].embedding in response")?;
        let tokens = val["usage"]["total_tokens"]
            .as_i64()
            .filter(|tokens| *tokens >= 0)
            .unwrap_or(est_tokens);
        let reported_cost = val["usage"]["cost"].as_f64().filter(|cost| *cost >= 0.0);
        let raw: Vec<f32> = arr
            .iter()
            .filter_map(|v| v.as_f64().map(|f| f as f32))
            .collect();
        let vec = fit_to_dim(&raw, EMBEDDING_DIM)
            .context("Embedding API returned an empty or zero vector")?;
        Ok((vec, tokens, reported_cost))
    }
}

fn resolve_embedding_cost(
    settings: &Settings,
    tokens: i64,
    reported_cost: Option<f64>,
) -> (f64, bool) {
    if let Some(cost) = reported_cost {
        return (cost, true);
    }
    if settings.is_local_embedding_base_url() {
        return (0.0, true);
    }
    if settings.has_custom_embedding_endpoint() {
        return (0.0, false);
    }
    let m = settings.embedding_model.to_ascii_lowercase();
    let rate_per_m = if m.contains("text-embedding-3-large") {
        0.13
    } else if m.contains("text-embedding-3-small") || m.contains("qwen3-embedding") {
        0.02
    } else if m.contains("gemini-embedding") || m.contains("text-embedding-004") {
        0.15
    } else {
        return (0.0, false);
    };
    ((tokens.max(0) as f64 / 1_000_000.0) * rate_per_m, true)
}

fn resolve_gemini_embedding_model(configured: &str) -> String {
    let trimmed = configured.trim();
    if trimmed.is_empty() || trimmed == "all-MiniLM-L6-v2" {
        "gemini-embedding-2".to_string()
    } else {
        trimmed.trim_start_matches("models/").to_string()
    }
}

fn resolve_openai_embedding_model(configured: &str) -> String {
    let trimmed = configured.trim();
    if trimmed.is_empty() || trimmed == "all-MiniLM-L6-v2" {
        "text-embedding-3-small".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Fits an arbitrary vector to 384 dims via Matryoshka slice/zero-pad + L2 normalization.
fn fit_to_dim(raw: &[f32], dim: usize) -> Option<Vec<f32>> {
    if raw.is_empty() || raw.iter().any(|x| !x.is_finite()) {
        return None;
    }
    let mut out = vec![0.0f32; dim];
    let n = raw.len().min(dim);
    out[..n].copy_from_slice(&raw[..n]);
    let norm = out.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm <= 1e-9 {
        return None;
    }
    for x in &mut out {
        *x /= norm;
    }
    Some(out)
}

fn cache_get_mru(cache: &Mutex<VecDeque<(String, Vec<f32>)>>, key: &str) -> Option<Vec<f32>> {
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let pos = guard.iter().position(|(k, _)| k == key)?;
    let (k, v) = guard.remove(pos)?;
    guard.push_back((k, v.clone()));
    Some(v)
}

fn cache_insert_mru(cache: &Mutex<VecDeque<(String, Vec<f32>)>>, key: String, val: Vec<f32>) {
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = guard.iter().position(|(k, _)| k == &key) {
        guard.remove(pos);
    } else if guard.len() >= QUERY_CACHE_CAP {
        guard.pop_front();
    }
    guard.push_back((key, val));
}

fn truncate_err(s: &str) -> String {
    s.chars().take(60).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_local_async_stays_offline_in_tests() {
        let tmp = tempfile::tempdir().unwrap();
        let embedder = Embedder::new(tmp.path().join("models"));
        embedder.warm_local_async();
        assert!(matches!(
            *embedder.local_state.lock().unwrap(),
            LocalModelState::Failed(_)
        ));
    }

    #[test]
    fn fit_to_dim_rejects_empty_zero_and_non_finite_vectors() {
        assert!(fit_to_dim(&[], EMBEDDING_DIM).is_none());
        assert!(fit_to_dim(&[0.0, 0.0, 0.0], EMBEDDING_DIM).is_none());
        assert!(fit_to_dim(&[1.0, f32::NAN], EMBEDDING_DIM).is_none());
        assert!(fit_to_dim(&[1.0, f32::INFINITY], EMBEDDING_DIM).is_none());

        let normed = fit_to_dim(&[3.0, 4.0], EMBEDDING_DIM).unwrap();
        assert_eq!(normed.len(), EMBEDDING_DIM);
        let norm: f32 = normed.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5);
    }

    #[test]
    fn gemini_embedding_defaults_to_current_ga_model() {
        assert_eq!(resolve_gemini_embedding_model(""), "gemini-embedding-2");
        assert_eq!(
            resolve_gemini_embedding_model("all-MiniLM-L6-v2"),
            "gemini-embedding-2"
        );
        assert_eq!(
            resolve_gemini_embedding_model("models/gemini-embedding-2"),
            "gemini-embedding-2"
        );
    }

    #[test]
    fn active_embedding_signature_covers_all_modes() {
        let mut settings = Settings::for_testing();
        assert_eq!(settings.embedding_mode, "fts_only");
        assert_eq!(active_embedding_signature(&settings), None);

        settings.embedding_mode = "local_onnx".to_string();
        settings.embedding_model = "".to_string();
        assert_eq!(
            active_embedding_signature(&settings).as_deref(),
            Some("local_onnx:all-MiniLM-L6-v2:384")
        );

        settings.embedding_mode = "api".to_string();
        settings.provider = "gemini".to_string();
        settings.embedding_model = "models/gemini-embedding-2".to_string();
        assert_eq!(
            active_embedding_signature(&settings).as_deref(),
            Some("api:gemini-embedding-2:384")
        );

        settings.provider = "openai_compatible".to_string();
        settings.embedding_model = "all-MiniLM-L6-v2".to_string();
        assert_eq!(
            active_embedding_signature(&settings).as_deref(),
            Some("api:text-embedding-3-small:384")
        );

        settings.embedding_model = "Qwen/Qwen3-Embedding-8B".to_string();
        assert_eq!(
            active_embedding_signature(&settings).as_deref(),
            Some("api:Qwen/Qwen3-Embedding-8B:384")
        );

        settings.provider = "gemini".to_string();
        settings.embedding_base_url = "https://gateway.example/v1".to_string();
        settings.embedding_model = "all-MiniLM-L6-v2".to_string();
        assert_eq!(
            active_embedding_signature(&settings).as_deref(),
            Some("api:text-embedding-3-small:384")
        );
    }

    #[test]
    fn query_cache_hits_isolates_model_sig_and_evicts_lru() {
        let cache = Mutex::new(VecDeque::with_capacity(QUERY_CACHE_CAP));
        for i in 0..QUERY_CACHE_CAP {
            cache_insert_mru(&cache, format!("sig_a\0\0q{i}"), vec![i as f32; 4]);
        }
        // Promote q0 to MRU so q1 becomes the LRU victim when inserting a new entry.
        assert_eq!(cache_get_mru(&cache, "sig_a\0\0q0"), Some(vec![0.0; 4]));
        cache_insert_mru(&cache, "sig_b\0\0q0".into(), vec![99.0; 4]);

        assert_eq!(cache.lock().unwrap().len(), QUERY_CACHE_CAP);
        assert_eq!(cache_get_mru(&cache, "sig_a\0\0q1"), None);
        assert_eq!(cache_get_mru(&cache, "sig_a\0\0q0"), Some(vec![0.0; 4]));
        assert_eq!(cache_get_mru(&cache, "sig_b\0\0q0"), Some(vec![99.0; 4]));
    }

    #[tokio::test]
    async fn embed_query_caches_loopback_hits_and_blocks_private_external() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_srv = calls.clone();
        let router = axum::Router::new().route(
            "/embeddings",
            axum::routing::post(move || {
                let c = calls_srv.clone();
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    let mut v = vec![0.0f32; EMBEDDING_DIM];
                    v[0] = 1.0;
                    axum::Json(json!({
                        "data": [{ "index": 0, "embedding": v }],
                        "usage": { "total_tokens": 5 }
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _srv = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let tmp = tempfile::tempdir().unwrap();
        let db = MemoryDb::open_in_memory().unwrap();
        let embedder = Embedder::new(tmp.path().join("models"));
        let settings = Settings {
            embedding_mode: "api".into(),
            embedding_model: "ads-embedding".into(),
            embedding_base_url: format!("http://{addr}"),
            ..Settings::for_testing()
        };

        let first = embedder
            .embed_query("how auth works", &settings, Some(&db), true)
            .await
            .unwrap();
        let second = embedder
            .embed_query("how auth works", &settings, Some(&db), true)
            .await
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Changing endpoint must isolate cache key, while non-local + allow_external_api=false is blocked.
        let mut ext_settings = settings.clone();
        ext_settings.embedding_base_url = "https://external.example/v1".into();
        assert!(
            embedder
                .embed_query("how auth works", &ext_settings, Some(&db), false)
                .await
                .is_none()
        );
    }

    #[test]
    fn memory_embed_text_includes_project_tags_and_files_when_present() {
        let full = memory_embed_text(
            Some("app-ui"),
            "Restricted tunnel-user",
            "Forward port only",
            "alice and bob connect to dev-box",
            &["ssh".into(), "  ".into(), "dev".into()],
            &["sshd.conf".into(), "authorized_keys".into()],
        );
        assert_eq!(
            full,
            "[app-ui] Restricted tunnel-user\nForward port only\nalice and bob connect to dev-box\ntags: ssh, dev\nfiles: sshd.conf, authorized_keys"
        );

        let minimal = memory_embed_text(Some("  "), "Title", "Summary", "Content", &[], &[]);
        assert_eq!(minimal, "Title\nSummary\nContent");
    }
}
