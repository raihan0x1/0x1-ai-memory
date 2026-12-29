use crate::config::{ProviderHttp, Settings};
use crate::models::{MemoryHit, ProviderBalanceView, RawEvent};
use crate::scrub::{redact_secrets, truncate_head_tail};
use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fmt;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedMemory {
    pub scope: Option<String>,
    #[serde(rename = "type")]
    pub memory_type: String,
    pub title: String,
    pub summary: String,
    pub content: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub supersedes_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkippedExtractionItem {
    pub title: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct ExtractionEnvelope {
    pub memories: Vec<ExtractedMemory>,
    pub skipped: Vec<SkippedExtractionItem>,
}

#[derive(Debug, Clone)]
pub struct LlmCallResult {
    pub memories: Result<ExtractionEnvelope, LlmFailure>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    pub estimated_cost_usd: f64,
    pub cost_known: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmFailureClass {
    Retryable,
    Terminal,
}

#[derive(Debug, Clone)]
pub struct LlmFailure {
    pub class: LlmFailureClass,
    pub message: String,
}

#[derive(Debug)]
struct ProviderError {
    class: LlmFailureClass,
    message: String,
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProviderError {}

fn provider_error(class: LlmFailureClass, message: impl Into<String>) -> anyhow::Error {
    ProviderError {
        class,
        message: message.into(),
    }
    .into()
}

pub(crate) fn failure_from_anyhow(error: &anyhow::Error) -> LlmFailure {
    let class = error
        .chain()
        .find_map(|source| source.downcast_ref::<ProviderError>())
        .map(|error| error.class)
        .unwrap_or_else(|| {
            let message = error.to_string().to_ascii_lowercase();
            let retryable = message.contains("timed out")
                || message.contains("timeout")
                || message.contains("request failed")
                || message.contains("connection")
                || message.contains("invalid json")
                || message.contains("failed to read")
                || message.contains("rate limit")
                || message.contains("overloaded")
                || message.contains("temporarily unavailable");
            if retryable {
                LlmFailureClass::Retryable
            } else {
                LlmFailureClass::Terminal
            }
        });
    LlmFailure {
        class,
        message: redact_secrets(&error.to_string()),
    }
}

fn http_status_error(provider: &str, status: reqwest::StatusCode) -> anyhow::Error {
    let class = if status.as_u16() == 408 || status.as_u16() == 429 || status.is_server_error() {
        LlmFailureClass::Retryable
    } else {
        LlmFailureClass::Terminal
    };
    provider_error(class, format!("Provider {provider} returned HTTP {status}"))
}

fn cli_exit_error(name: &str, stderr: &str) -> anyhow::Error {
    let lower = stderr.to_ascii_lowercase();
    let retryable = [
        "rate limit",
        "too many requests",
        "429",
        "timeout",
        "timed out",
        "overloaded",
        "temporarily unavailable",
        "connection",
        "network",
        "500",
        "502",
        "503",
        "504",
    ]
    .iter()
    .any(|needle| lower.contains(needle));
    provider_error(
        if retryable {
            LlmFailureClass::Retryable
        } else {
            LlmFailureClass::Terminal
        },
        format!(
            "{name} failed: {}",
            truncate_head_tail(&redact_secrets(stderr), 300)
        ),
    )
}

#[derive(Debug, Clone, Serialize)]
pub struct ConnectionTestResult {
    pub ok: bool,
    pub status: &'static str,
    pub provider: String,
    pub model: String,
    pub latency_ms: u64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    pub estimated_cost_usd: f64,
    pub cost_known: bool,
    pub message: String,
}

#[derive(Clone)]
pub struct MemoryLlmClient {
    http: ProviderHttp,
}

impl Default for MemoryLlmClient {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryLlmClient {
    pub fn new() -> Self {
        Self {
            http: ProviderHttp::new(Duration::from_secs(45)),
        }
    }

    /// Stateless per-turn distillation. Strictly respects chosen provider with ZERO silent fallback.
    pub async fn distill_turn(
        &self,
        settings: &Settings,
        project_name: &str,
        source_client: &str,
        events: &[RawEvent],
        existing_recent: &[MemoryHit],
    ) -> LlmCallResult {
        if settings.provider == "none" {
            return LlmCallResult {
                memories: Err(LlmFailure {
                    class: LlmFailureClass::Terminal,
                    message: "Zero-LLM mode is active (provider = none)".into(),
                }),
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                estimated_cost_usd: 0.0,
                cost_known: true,
            };
        }
        let (system_prompt, user_prompt) =
            build_distill_prompts(project_name, source_client, events, existing_recent);

        let raw = match self
            .complete_json(settings, &system_prompt, &user_prompt, 900)
            .await
        {
            Ok(raw) => raw,
            Err(error) => {
                return LlmCallResult {
                    memories: Err(failure_from_anyhow(&error)),
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_creation_tokens: 0,
                    estimated_cost_usd: 0.0,
                    cost_known: true,
                };
            }
        };

        LlmCallResult {
            memories: parse_extraction_json(&raw.text).map_err(|_| LlmFailure {
                class: LlmFailureClass::Retryable,
                message: "The model response did not contain a valid memory extraction".into(),
            }),
            input_tokens: raw.input_tokens,
            output_tokens: raw.output_tokens,
            cache_read_tokens: raw.cache_read_tokens,
            cache_creation_tokens: raw.cache_creation_tokens,
            estimated_cost_usd: raw.cost_usd,
            cost_known: raw.cost_known,
        }
    }

    /// Check the provider with a synthetic extraction and preserve the usage it reports.
    pub async fn test_connection(&self, settings: &Settings) -> ConnectionTestResult {
        if settings.provider == "none" {
            return ConnectionTestResult {
                ok: true,
                status: "ok",
                provider: "none".into(),
                model: "zero-llm".into(),
                latency_ms: 0,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                estimated_cost_usd: 0.0,
                cost_known: true,
                message: "Distillation is off. No model request was sent.".into(),
            };
        }
        let start = std::time::Instant::now();
        let (usage, error) = match self
            .complete_json(
                settings,
                r#"Return one memory as JSON in this shape: {"memories":[{"scope":"project","type":"bugfix","title":"...","summary":"...","content":"..."}]}."#,
                "Extract one memory from this synthetic example: The application now validates its inputs before writing a file.",
                256,
            )
            .await
        {
            Ok(raw) => {
                let valid = parse_extraction_json(&raw.text).is_ok_and(|envelope| {
                    envelope.memories.iter().take(3).any(|memory| {
                        !memory.title.trim().is_empty() && !memory.summary.trim().is_empty()
                    })
                });
                let error = (!valid).then(|| {
                    "The model responded but could not produce a valid sample memory.".into()
                });
                (
                    (
                        raw.input_tokens,
                        raw.output_tokens,
                        raw.cache_read_tokens,
                        raw.cache_creation_tokens,
                        raw.cost_usd,
                        raw.cost_known,
                    ),
                    error,
                )
            }
            Err(e) => (
                (0, 0, 0, 0, 0.0, true),
                Some(format!(
                    "Connection failed: {}",
                    redact_secrets(&e.to_string())
                )),
            ),
        };
        let (
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            estimated_cost_usd,
            cost_known,
        ) = usage;
        let ok = error.is_none();
        ConnectionTestResult {
            ok,
            status: if ok { "ok" } else { "error" },
            provider: settings.provider.clone(),
            model: settings.model.clone(),
            latency_ms: start.elapsed().as_millis() as u64,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            estimated_cost_usd,
            cost_known,
            message: error.unwrap_or_else(|| "The model returned a valid sample memory.".into()),
        }
    }

    pub(crate) async fn complete_json(
        &self,
        settings: &Settings,
        system_prompt: &str,
        user_prompt: &str,
        max_output_tokens: i64,
    ) -> Result<RawCompletion> {
        // Guardrail: exact dispatch by configured provider; NEVER silently fall back to coding subscriptions.
        match settings.provider.as_str() {
            "openrouter" | "openai_compatible" | "ollama" => {
                self.call_openai_compat(settings, system_prompt, user_prompt, max_output_tokens)
                    .await
            }
            "gemini" => {
                self.call_gemini(settings, system_prompt, user_prompt, max_output_tokens)
                    .await
            }
            "cli_claude" => {
                self.call_cli_claude(settings, system_prompt, user_prompt)
                    .await
            }
            "cli_codex" => {
                self.call_cli_codex(settings, system_prompt, user_prompt)
                    .await
            }
            "cli_agy" => {
                self.call_cli_agy(settings, system_prompt, user_prompt)
                    .await
            }
            other => Err(provider_error(
                LlmFailureClass::Terminal,
                format!("Unsupported provider: {other}"),
            )),
        }
    }

    async fn call_openai_compat(
        &self,
        settings: &Settings,
        system_prompt: &str,
        user_prompt: &str,
        max_output_tokens: i64,
    ) -> Result<RawCompletion> {
        let is_openrouter = settings.provider == "openrouter";
        let base = settings.effective_base_url();
        let url = format!("{base}/chat/completions");
        let api_key = settings.resolve_api_key();
        if is_openrouter && api_key.is_none() {
            return Err(provider_error(
                LlmFailureClass::Terminal,
                "Missing OpenRouter API key (set api_key or env:OPENROUTER_API_KEY)",
            ));
        }
        let model = if settings.model.trim().is_empty() {
            if settings.provider == "ollama" {
                "qwen2.5-coder:7b".to_string()
            } else {
                "google/gemini-2.5-flash-lite".to_string()
            }
        } else {
            settings.model.clone()
        };

        let mut body = json!({
            "model": model,
            "temperature": 0.1,
            "max_tokens": max_output_tokens,
            "response_format": { "type": "json_object" },
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ]
        });
        if is_openrouter {
            // Avoid hidden reasoning token burn and request exact usage/cost metadata.
            body["reasoning"] = json!({ "enabled": false });
            body["usage"] = json!({ "include": true });
        }

        let mut req = self.http.for_settings(settings).post(&url).json(&body);
        if let Some(key) = api_key {
            req = req.bearer_auth(key);
        }
        if is_openrouter {
            req = req
                .header("HTTP-Referer", "https://github.com/0x1-ai-memory")
                .header("X-Title", "0x1-ai-memory");
        }

        let resp = req.send().await.context("HTTP LLM request failed")?;
        let status = resp.status();
        if !status.is_success() {
            return Err(http_status_error(&settings.provider, status));
        }

        let resp_text = resp.text().await.context("Failed to read LLM response")?;
        let v: serde_json::Value =
            serde_json::from_str(&resp_text).context("Invalid JSON from LLM provider")?;
        let text = v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let input_tokens = v["usage"]["prompt_tokens"].as_i64().unwrap_or(0).max(0);
        let output_tokens = v["usage"]["completion_tokens"].as_i64().unwrap_or(0).max(0);
        let (cache_read_tokens, cache_creation_tokens) = extract_openai_cache_tokens(&v["usage"]);
        let reported_cost = v["usage"]["cost"].as_f64().filter(|cost| *cost >= 0.0);
        let (cost_usd, cost_known) = resolve_completion_cost(
            reported_cost,
            settings.is_local_base_url(),
            &settings.provider,
            &model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
        );

        Ok(RawCompletion {
            text,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            cost_usd,
            cost_known,
        })
    }

    async fn call_gemini(
        &self,
        settings: &Settings,
        system_prompt: &str,
        user_prompt: &str,
        max_output_tokens: i64,
    ) -> Result<RawCompletion> {
        let api_key = settings
            .resolve_api_key()
            .context("Missing Gemini API key (set api_key or env:GEMINI_API_KEY)")?;
        let base = settings.effective_base_url();
        let model = if settings.model.trim().is_empty() {
            "gemini-2.5-flash-lite".to_string()
        } else {
            settings.model.trim_start_matches("google/").to_string()
        };
        let url = format!("{base}/models/{model}:generateContent");
        let body = json!({
            "systemInstruction": { "parts": [{ "text": system_prompt }] },
            "contents": [{ "role": "user", "parts": [{ "text": user_prompt }] }],
            "generationConfig": {
                "temperature": 0.1,
                "maxOutputTokens": max_output_tokens,
                "responseMimeType": "application/json"
            }
        });

        let resp = self
            .http
            .for_settings(settings)
            .post(&url)
            .header("x-goog-api-key", api_key)
            .json(&body)
            .send()
            .await
            .context("Gemini request failed")?;
        let status = resp.status();
        if !status.is_success() {
            return Err(http_status_error("gemini", status));
        }

        let resp_text = resp
            .text()
            .await
            .context("Failed to read Gemini response")?;
        let v: serde_json::Value =
            serde_json::from_str(&resp_text).context("Invalid JSON from Gemini provider")?;
        let text = v["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .unwrap_or("")
            .to_string();
        let input_tokens = v["usageMetadata"]["promptTokenCount"]
            .as_i64()
            .unwrap_or(0)
            .max(0);
        let output_tokens = v["usageMetadata"]["candidatesTokenCount"]
            .as_i64()
            .unwrap_or(0)
            .max(0);
        let cache_read_tokens = v["usageMetadata"]["cachedContentTokenCount"]
            .as_i64()
            .unwrap_or(0)
            .max(0);
        let (cost_usd, cost_known) = resolve_completion_cost(
            None,
            settings.is_local_base_url(),
            "gemini",
            &model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
        );

        Ok(RawCompletion {
            text,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens: 0,
            cost_usd,
            cost_known,
        })
    }

    /// Strictly opt-in Claude CLI passthrough with recursion guard and disabled hooks/MCP/persistence.
    async fn call_cli_claude(
        &self,
        settings: &Settings,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<RawCompletion> {
        let combined = format!("{system_prompt}\n\n{user_prompt}");
        let mut cmd = Command::new("claude");
        cmd.kill_on_drop(true)
            .env("OX1_MEMORY_INTERNAL", "1")
            .arg("-p")
            .arg(&combined)
            .arg("--output-format")
            .arg("json")
            .arg("--no-session-persistence")
            .arg("--tools")
            .arg("")
            .arg("--strict-mcp-config")
            .arg("--settings")
            .arg(r#"{"disableAllHooks":true}"#);
        if !settings.model.trim().is_empty() && !settings.model.contains('/') {
            cmd.arg("--model").arg(&settings.model);
        }
        let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
            .await
            .context("claude -p timed out")?
            .context("Failed to spawn `claude` CLI")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(cli_exit_error("claude -p", &err));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let v: serde_json::Value =
            serde_json::from_str(&stdout).unwrap_or_else(|_| json!({ "result": stdout }));
        let text = v["result"].as_str().unwrap_or(&stdout).to_string();
        let input_tokens = v["usage"]["input_tokens"]
            .as_i64()
            .unwrap_or((combined.len() / 4) as i64)
            .max(0);
        let output_tokens = v["usage"]["output_tokens"]
            .as_i64()
            .unwrap_or((text.len() / 4) as i64)
            .max(0);
        let (cache_read_tokens, cache_creation_tokens) = extract_openai_cache_tokens(&v["usage"]);
        Ok(RawCompletion {
            text,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            cost_usd: 0.0,
            cost_known: true,
        })
    }

    /// Strictly opt-in Codex CLI passthrough with recursion guard and disabled hooks.
    async fn call_cli_codex(
        &self,
        settings: &Settings,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<RawCompletion> {
        let combined = format!("{system_prompt}\n\n{user_prompt}");
        let mut cmd = Command::new("codex");
        cmd.kill_on_drop(true)
            .env("OX1_MEMORY_INTERNAL", "1")
            .arg("exec")
            .arg(&combined)
            .arg("--ephemeral")
            .arg("--skip-git-repo-check")
            .arg("-s")
            .arg("read-only")
            .arg("-c")
            .arg("features.hooks=false")
            .arg("-c")
            .arg("features.codex_hooks=false")
            .arg("-c")
            .arg("mcp_servers={}");
        if !settings.model.trim().is_empty() && !settings.model.contains('/') {
            cmd.arg("-m").arg(&settings.model);
        }
        let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
            .await
            .context("codex exec timed out")?
            .context("Failed to spawn `codex` CLI")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(cli_exit_error("codex exec", &err));
        }
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        Ok(RawCompletion {
            input_tokens: (combined.len() / 4) as i64,
            output_tokens: (text.len() / 4) as i64,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            text,
            cost_usd: 0.0,
            cost_known: true,
        })
    }

    /// Strictly opt-in Antigravity CLI passthrough with OX1_MEMORY_INTERNAL=1 recursion guard.
    async fn call_cli_agy(
        &self,
        settings: &Settings,
        system_prompt: &str,
        user_prompt: &str,
    ) -> Result<RawCompletion> {
        let combined = format!("{system_prompt}\n\n{user_prompt}");
        let mut cmd = Command::new("agy");
        cmd.kill_on_drop(true)
            .env("OX1_MEMORY_INTERNAL", "1")
            .arg("-p")
            .arg(&combined)
            .arg("--output-format")
            .arg("json")
            .arg("--disable-slash-commands");
        if !settings.model.trim().is_empty() && !settings.model.contains('/') {
            cmd.arg("--model").arg(&settings.model);
        }
        let out = tokio::time::timeout(Duration::from_secs(45), cmd.output())
            .await
            .context("agy -p timed out")?
            .context("Failed to spawn `agy` CLI")?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            return Err(cli_exit_error("agy -p", &err));
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let v: serde_json::Value =
            serde_json::from_str(&stdout).unwrap_or_else(|_| json!({ "result": stdout }));
        let text = v["result"].as_str().unwrap_or(&stdout).to_string();
        Ok(RawCompletion {
            input_tokens: (combined.len() / 4) as i64,
            output_tokens: (text.len() / 4) as i64,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            text,
            cost_usd: 0.0,
            cost_known: true,
        })
    }

    /// Fetches provider key spend / credit balance when the active provider exposes a standard-key API.
    pub async fn fetch_provider_balance(&self, settings: &Settings) -> ProviderBalanceView {
        let fetched_at = Utc::now().to_rfc3339();
        let mut out = ProviderBalanceView {
            provider: settings.provider.clone(),
            supported: false,
            source: None,
            currency: "USD".into(),
            key_usage_total_usd: None,
            key_usage_daily_usd: None,
            key_usage_weekly_usd: None,
            key_usage_monthly_usd: None,
            limit_usd: None,
            limit_remaining_usd: None,
            limit_reset: None,
            account_balance: None,
            granted_balance: None,
            topped_up_balance: None,
            is_available: None,
            note: None,
            fetched_at,
        };

        if settings.provider == "openrouter" {
            out.supported = true;
            out.source = Some("openrouter_key".into());
            let Some(key) = settings.resolve_api_key() else {
                out.note = Some("Add an OpenRouter API key to view key spend and limits.".into());
                return out;
            };
            let url = format!("{}/key", settings.effective_base_url());
            return self
                .read_openrouter_key_balance(settings, &key, &url, out)
                .await;
        }

        if let Some(ds_url) = deepseek_balance_url(settings) {
            out.supported = true;
            out.source = Some("deepseek_balance".into());
            let Some(key) = settings.resolve_api_key() else {
                out.note = Some("Add a DeepSeek API key to view account balance.".into());
                return out;
            };
            return self
                .read_deepseek_balance(settings, &key, &ds_url, out)
                .await;
        }

        out.note = Some(match settings.provider.as_str() {
            "none" | "ollama" => "Local/disabled distillation mode incurs $0 provider charges.".into(),
            _ if settings.is_local_base_url() => {
                "Local endpoints do not expose remote billing balances ($0 estimate).".into()
            }
            _ => "Remote balance lookup is only supported for OpenRouter and Direct DeepSeek keys; local usage ledger totals still track all calls.".into(),
        });
        out
    }

    async fn read_openrouter_key_balance(
        &self,
        settings: &Settings,
        api_key: &str,
        url: &str,
        mut out: ProviderBalanceView,
    ) -> ProviderBalanceView {
        let Ok(resp) = self
            .http
            .for_settings(settings)
            .get(url)
            .bearer_auth(api_key)
            .send()
            .await
        else {
            out.note = Some("Could not reach OpenRouter `/api/v1/key`.".into());
            return out;
        };
        if !resp.status().is_success() {
            out.note = Some(format!(
                "OpenRouter `/api/v1/key` returned HTTP {}.",
                resp.status()
            ));
            return out;
        }
        let Ok(v) = resp.json::<serde_json::Value>().await else {
            out.note = Some("Invalid JSON from OpenRouter `/api/v1/key`.".into());
            return out;
        };
        let data = &v["data"];
        out.key_usage_total_usd = data["usage"].as_f64();
        out.key_usage_daily_usd = data["usage_daily"].as_f64();
        out.key_usage_weekly_usd = data["usage_weekly"].as_f64();
        out.key_usage_monthly_usd = data["usage_monthly"].as_f64();
        out.limit_usd = data["limit"].as_f64();
        out.limit_remaining_usd = data["limit_remaining"].as_f64();
        out.limit_reset = data["limit_reset"].as_str().map(ToOwned::to_owned);
        if out.limit_remaining_usd.is_none() {
            out.note = Some(
                "No per-key credit limit is configured in OpenRouter (account wallet balance requires a Management Key)."
                    .into(),
            );
        }
        out
    }

    async fn read_deepseek_balance(
        &self,
        settings: &Settings,
        api_key: &str,
        url: &str,
        mut out: ProviderBalanceView,
    ) -> ProviderBalanceView {
        let Ok(resp) = self
            .http
            .for_settings(settings)
            .get(url)
            .bearer_auth(api_key)
            .send()
            .await
        else {
            out.note = Some("Could not reach DeepSeek `/user/balance`.".into());
            return out;
        };
        if !resp.status().is_success() {
            out.note = Some(format!(
                "DeepSeek `/user/balance` returned HTTP {}.",
                resp.status()
            ));
            return out;
        }
        let Ok(v) = resp.json::<serde_json::Value>().await else {
            out.note = Some("Invalid JSON from DeepSeek `/user/balance`.".into());
            return out;
        };
        out.is_available = v["is_available"].as_bool();
        if let Some(infos) = v["balance_infos"].as_array()
            && let Some(chosen) = infos
                .iter()
                .find(|i| i["currency"].as_str() == Some("USD"))
                .or_else(|| infos.first())
        {
            if let Some(curr) = chosen["currency"].as_str() {
                out.currency = curr.to_string();
            }
            out.account_balance = chosen["total_balance"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| chosen["total_balance"].as_f64());
            out.granted_balance = chosen["granted_balance"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| chosen["granted_balance"].as_f64());
            out.topped_up_balance = chosen["topped_up_balance"]
                .as_str()
                .and_then(|s| s.parse::<f64>().ok())
                .or_else(|| chosen["topped_up_balance"].as_f64());
        }
        out
    }
}

fn deepseek_balance_url(settings: &Settings) -> Option<String> {
    if settings.provider != "openai_compatible" && settings.provider != "deepseek" {
        return None;
    }
    let parsed = reqwest::Url::parse(&settings.effective_base_url()).ok()?;
    let host = parsed.host_str()?;
    if host == "api.deepseek.com"
        || host.ends_with(".deepseek.com")
        || parsed.path().starts_with("/deepseek-mock")
    {
        let origin = parsed.origin().ascii_serialization();
        let prefix = parsed
            .path()
            .strip_suffix("/v1")
            .unwrap_or(parsed.path())
            .trim_end_matches('/');
        if prefix.is_empty() {
            return Some(format!("{origin}/user/balance"));
        }
        return Some(format!("{origin}{prefix}/user/balance"));
    }
    None
}

pub(crate) struct RawCompletion {
    pub(crate) text: String,
    pub(crate) input_tokens: i64,
    pub(crate) output_tokens: i64,
    pub(crate) cache_read_tokens: i64,
    pub(crate) cache_creation_tokens: i64,
    pub(crate) cost_usd: f64,
    pub(crate) cost_known: bool,
}

fn extract_openai_cache_tokens(usage: &serde_json::Value) -> (i64, i64) {
    let cache_read = usage["prompt_tokens_details"]["cached_tokens"]
        .as_i64()
        .or_else(|| usage["cache_read_input_tokens"].as_i64())
        .unwrap_or(0)
        .max(0);
    let cache_creation = usage["prompt_tokens_details"]["cache_write_tokens"]
        .as_i64()
        .or_else(|| usage["cache_creation_input_tokens"].as_i64())
        .unwrap_or(0)
        .max(0);
    (cache_read, cache_creation)
}

fn resolve_completion_cost(
    reported_cost: Option<f64>,
    is_local: bool,
    provider: &str,
    model: &str,
    in_tokens: i64,
    out_tokens: i64,
    cache_read_tokens: i64,
) -> (f64, bool) {
    if let Some(cost) = reported_cost {
        return (cost, true);
    }
    if is_local {
        return (0.0, true);
    }
    match estimate_cost_usd(provider, model, in_tokens, out_tokens, cache_read_tokens) {
        Some(cost) => (cost, true),
        None => (0.0, false),
    }
}

/// Renders the prompt's event lines and returns how many leading events it included,
/// so the caller marks only those as Processed and leaves the rest pending.
pub fn distill_events_block(events: &[RawEvent]) -> (String, usize) {
    events_block(&events[..events.len().min(30)], 900, 7_500)
}

pub(crate) fn events_block(
    events: &[RawEvent],
    per_event_chars: usize,
    max_len: usize,
) -> (String, usize) {
    let mut block = String::new();
    let mut included = 0;
    for ev in events {
        let tool = ev.tool_name.as_deref().unwrap_or("-");
        let snippet = truncate_head_tail(&redact_secrets(&ev.payload_json), per_event_chars);
        block.push_str(&format!(
            "[{} | tool:{}] {}\n",
            ev.event_type, tool, snippet
        ));
        included += 1;
        if block.len() > max_len {
            break;
        }
    }
    (block, included)
}

fn build_distill_prompts(
    project_name: &str,
    source_client: &str,
    events: &[RawEvent],
    existing_recent: &[MemoryHit],
) -> (String, String) {
    let system = r#"You are 0x1-ai-memory's stateless per-turn memory distiller.
Most coding turns produce NO durable memories and should return {"memories":[]}.
Extract ONLY non-obvious tacit knowledge that a future AI agent (Claude Code, Codex, Antigravity) cannot easily discover by reading the codebase or `git log`:
- Architectural or design decisions AND their rationale / rejected alternatives
- Non-obvious bug root causes, subtle runtime gotchas, or environment/infra/prod traps
- Explicit user preferences or workflow rules

Rules:
1. Return {"memories":[]} for routine work: ordinary code edits, refactors, test additions, file moves/CSS splits, README/badge/asset updates, PR/merge play-by-play, exploration noise (ls/grep/reads), or anything already listed under Existing memories below.
2. Return at most 2 concise memories per turn (0 or 1 is strongly preferred).
3. Valid memory types: "decision", "bugfix", "architecture", "preference", "pattern", "session_summary".
4. Use scope "global" ONLY for `type: "preference"` that applies across ALL unrelated repositories (coding style, language, personal tool rules). Never put repo-specific branches (e.g. `dev`), env vars, services, or project conventions in "global" — use "project".
5. If a new decision replaces an existing memory listed below, set "supersedes_id" to that memory's exact id.
6. Never include secrets, tokens, or credentials.
7. Keep concrete identifiers verbatim in summary/content: people's names, hosts, IPs, ports, users/roles, DB/container/service names (write "Iqbal and Nuri", not "engineers"). Tags must include those identifiers plus the words the user would search with, in the user's own language too (e.g. "junior", "akses").

Respond ONLY with valid JSON matching:
{"memories":[{"scope":"project","type":"decision","title":"<=80 chars","summary":"1-2 concise sentences","content":"Key details, rationale, gotchas","files":["path/to/file"],"tags":["tag"],"supersedes_id":null}]}"#.to_string();

    let mut existing_block = String::new();
    for m in existing_recent.iter().take(20) {
        existing_block.push_str(&format!(
            "- {} [{}|{}]: {} — {}\n",
            m.id, m.scope, m.memory_type, m.title, m.summary
        ));
    }

    let (events_block, _) = distill_events_block(events);

    let user = format!(
        "Project: {project_name}\nSource AI client: {source_client}\n\nExisting memories (avoid duplicates; set supersedes_id only if replaced):\n{}\nTurn events:\n{}",
        if existing_block.is_empty() {
            "(none)\n"
        } else {
            &existing_block
        },
        events_block
    );

    (system, user)
}

pub(crate) fn parse_extraction_value(trimmed: &str) -> Result<serde_json::Value> {
    if let Ok(value) = serde_json::from_str(trimmed) {
        return Ok(value);
    }
    // Extract from ```json ... ``` or outermost { ... }
    let candidate = trimmed
        .find('{')
        .zip(trimmed.rfind('}'))
        .filter(|(start, end)| end > start)
        .map_or(trimmed, |(start, end)| &trimmed[start..=end]);
    serde_json::from_str(candidate).with_context(|| {
        format!(
            "Failed to parse extraction JSON: {}",
            truncate_head_tail(&redact_secrets(trimmed), 240)
        )
    })
}

fn parse_extraction_item(
    item: &serde_json::Value,
) -> std::result::Result<ExtractedMemory, SkippedExtractionItem> {
    let fallback_title = item
        .as_object()
        .and_then(|obj| obj.get("title"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let mem = serde_json::from_value::<ExtractedMemory>(item.clone()).map_err(|err| {
        SkippedExtractionItem {
            title: fallback_title,
            reason: truncate_head_tail(&redact_secrets(&err.to_string()), 160),
        }
    })?;
    match (mem.title.trim().is_empty(), mem.summary.trim().is_empty()) {
        (true, true) => Err(SkippedExtractionItem {
            title: mem.title,
            reason: "missing title and summary".into(),
        }),
        (true, false) => Err(SkippedExtractionItem {
            title: mem.title,
            reason: "missing title".into(),
        }),
        (false, true) => Err(SkippedExtractionItem {
            title: mem.title,
            reason: "missing summary".into(),
        }),
        (false, false) => Ok(mem),
    }
}

pub fn parse_extraction_json(raw: &str) -> Result<ExtractionEnvelope> {
    let trimmed = raw.trim();
    let value = parse_extraction_value(trimmed)?;
    let items = value
        .as_object()
        .and_then(|obj| obj.get("memories"))
        .and_then(|memories| memories.as_array())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Extraction JSON must be an object with a memories array: {}",
                truncate_head_tail(&redact_secrets(trimmed), 240)
            )
        })?;
    let mut memories = Vec::with_capacity(items.len());
    let mut skipped = Vec::new();
    for item in items {
        match parse_extraction_item(item) {
            Ok(mem) => memories.push(mem),
            Err(skip) => skipped.push(skip),
        }
    }
    Ok(ExtractionEnvelope { memories, skipped })
}

/// Strict no-guess pricing: returns `None` when a remote model's tariff is not in the known table,
/// so the ledger records `cost_known = false` instead of fabricating a USD estimate.
pub fn estimate_cost_usd(
    provider: &str,
    model: &str,
    in_tokens: i64,
    out_tokens: i64,
    cache_read_tokens: i64,
) -> Option<f64> {
    let m = model.to_ascii_lowercase();
    if provider == "none"
        || provider == "ollama"
        || provider.starts_with("cli_")
        || m.ends_with(":free")
    {
        return Some(0.0);
    }
    // Approximate USD per 1M tokens (input, cache_read, output) for known models.
    let (in_rate, cache_read_rate, out_rate) = if m.contains("flash-lite") || m.contains("nano") {
        (0.10, 0.01, 0.40)
    } else if m.contains("flash") || m.contains("mini") || m.contains("deepseek") {
        (0.25, 0.025, 1.00)
    } else if m.contains("haiku") {
        (0.80, 0.08, 4.00)
    } else if m.contains("sonnet") {
        (3.00, 0.30, 15.00)
    } else if m.contains("opus") {
        (15.00, 1.50, 75.00)
    } else if m.contains("gpt-4o") || m.contains("gpt-5") {
        (2.50, 0.25, 10.00)
    } else {
        return None;
    };
    let cached = cache_read_tokens.clamp(0, in_tokens.max(0));
    let uncached_in = in_tokens.max(0).saturating_sub(cached);
    Some(
        ((uncached_in as f64 / 1_000_000.0) * in_rate)
            + ((cached as f64 / 1_000_000.0) * cache_read_rate)
            + ((out_tokens.max(0) as f64 / 1_000_000.0) * out_rate),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_and_raw_extraction_json() {
        let fenced = "```json\n{\"memories\":[{\"scope\":\"project\",\"type\":\"bugfix\",\"title\":\"Fix CORS header\",\"summary\":\"Added localhost origin\",\"content\":\"Allowed 127.0.0.1\",\"files\":[\"src/server.rs\"],\"tags\":[\"cors\"],\"supersedes_id\":null}]}\n```";
        let env = parse_extraction_json(fenced).unwrap();
        assert_eq!(env.memories.len(), 1);
        assert!(env.skipped.is_empty());
        assert_eq!(env.memories[0].title, "Fix CORS header");
    }

    #[test]
    fn parse_extraction_json_accepts_empty_skips_invalid_items_and_rejects_malformed() {
        let empty = parse_extraction_json(r#"{"memories":[]}"#).unwrap();
        assert!(empty.memories.is_empty());
        assert!(empty.skipped.is_empty());

        for malformed in [
            "{}",
            r#"{"status":"ok"}"#,
            r#"{"memories":"not-an-array"}"#,
            "not json at all",
        ] {
            assert!(
                parse_extraction_json(malformed).is_err(),
                "expected malformed output to fail: {malformed}"
            );
        }

        let mixed = r#"{
            "memories": [
                {"scope":"project","type":"decision","title":"Use WAL","summary":"Enable SQLite WAL","content":"Better concurrency"},
                {"scope":"project","type":"decision","title":"Missing content","summary":"Incomplete"},
                {"scope":"project","type":"decision","title":"   ","summary":"Blank title","content":"Body"}
            ]
        }"#;
        let env = parse_extraction_json(mixed).unwrap();
        assert_eq!(env.memories.len(), 1);
        assert_eq!(env.memories[0].title, "Use WAL");
        assert_eq!(env.skipped.len(), 2);
        assert_eq!(env.skipped[0].title, "Missing content");
        assert!(env.skipped[0].reason.contains("content"));
        assert_eq!(env.skipped[1].reason, "missing title");
    }

    #[test]
    fn free_ollama_known_and_unknown_model_pricing() {
        assert_eq!(
            estimate_cost_usd("ollama", "qwen2.5-coder:7b", 5000, 500, 0),
            Some(0.0)
        );
        assert_eq!(
            estimate_cost_usd("openrouter", "cohere/north-mini:free", 5000, 500, 0),
            Some(0.0)
        );
        let uncached = estimate_cost_usd(
            "openrouter",
            "google/gemini-2.5-flash-lite",
            10_000,
            1_000,
            0,
        )
        .unwrap();
        let cached = estimate_cost_usd(
            "openrouter",
            "google/gemini-2.5-flash-lite",
            10_000,
            1_000,
            8_000,
        )
        .unwrap();
        assert!(uncached > cached && cached > 0.0);
        // Unknown remote model returns None instead of fabricating a guess.
        assert_eq!(
            estimate_cost_usd(
                "openai_compatible",
                "acme/custom-distiller-v1",
                10_000,
                1_000,
                0
            ),
            None
        );
    }

    #[test]
    fn extracts_openai_and_anthropic_cache_token_fields() {
        let openai = json!({
            "prompt_tokens_details": { "cached_tokens": 1200, "cache_write_tokens": 300 }
        });
        assert_eq!(extract_openai_cache_tokens(&openai), (1200, 300));
        let claude = json!({
            "cache_read_input_tokens": 900,
            "cache_creation_input_tokens": 150
        });
        assert_eq!(extract_openai_cache_tokens(&claude), (900, 150));
    }

    #[test]
    fn build_distill_prompts_renders_up_to_20_scoped_existing_memories_and_strict_rules() {
        let mut existing: Vec<MemoryHit> = (0..22)
            .map(|i| MemoryHit {
                id: format!("mem_{i}"),
                scope: if i == 0 { "global" } else { "project" }.into(),
                project_id: if i == 0 { None } else { Some("p1".into()) },
                project_name: None,
                session_id: None,
                source_client: "antigravity".into(),
                memory_type: if i == 0 { "preference" } else { "decision" }.into(),
                title: format!("Title {i}"),
                summary: format!("Summary {i}"),
                status: "active".into(),
                files: Vec::new(),
                tags: Vec::new(),
                superseded_by: None,
                stale_at: None,
                stale_reason: None,
                corrections: Vec::new(),
                recall_count: 0,
                last_recalled_at: None,
                last_recalled_clients: Vec::new(),
                updated_at: "2026-11-28T00:00:00Z".into(),
                score: 1.0,
                explain: None,
            })
            .collect();
        let events = vec![RawEvent {
            id: "ev_1".into(),
            session_id: "s1".into(),
            project_id: "p1".into(),
            source_client: "codex".into(),
            event_type: "prompt".into(),
            tool_name: None,
            payload_json: "{\"prompt\":\"hi\"}".into(),
            state: "pending".into(),
            deferred_reason: None,
            created_at: "2026-11-28T00:00:00Z".into(),
            batch_id: None,
            attempts: 0,
            next_attempt_at: None,
            failure_reason: None,
        }];

        let (sys, user) = build_distill_prompts("demo", "codex", &events, &existing);
        assert!(sys.contains("at most 2 concise memories"));
        assert!(sys.contains("tacit knowledge"));
        assert!(sys.contains("concrete identifiers verbatim"));
        assert!(user.contains("- mem_0 [global|preference]: Title 0"));
        assert!(user.contains("- mem_19 [project|decision]: Title 19"));
        assert!(!user.contains("mem_20"));
        existing.clear();
    }
}
