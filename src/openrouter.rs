//! OpenRouter API wrapper.

use anyhow::{Context, Result, bail};
use reqwest::{Client, Response};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::OpenRouterConfig;

#[derive(Debug, Clone)]
pub struct OpenRouterClient {
    chat_client: Client,
    models_client: Client,
    base_url: String,
    api_key_env: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSuggestion {
    pub id: String,
    pub name: Option<String>,
}

impl OpenRouterClient {
    pub fn new(config: &OpenRouterConfig) -> Result<Self> {
        Ok(Self {
            chat_client: Client::builder()
                .user_agent(format!("token-counter/{}", env!("CARGO_PKG_VERSION")))
                .build()
                .context("building OpenRouter chat HTTP client")?,
            models_client: Client::builder()
                .user_agent(format!("token-counter/{}", env!("CARGO_PKG_VERSION")))
                .timeout(Duration::from_secs(15))
                .build()
                .context("building OpenRouter model-list HTTP client")?,
            base_url: config.base_url.trim_end_matches('/').to_string(),
            api_key_env: config.api_key_env.clone(),
        })
    }

    pub fn api_key_env(&self) -> &str {
        &self.api_key_env
    }

    pub fn api_key(&self) -> Result<String> {
        let value = std::env::var(&self.api_key_env)
            .with_context(|| format!("reading `{}` for OpenRouter API key", self.api_key_env))?;
        if value.trim().is_empty() {
            bail!("`{}` is set but empty", self.api_key_env);
        }
        Ok(value)
    }

    pub async fn list_models(&self) -> Result<Vec<ModelSuggestion>> {
        let url = format!("{}/models", self.base_url);
        let mut req = self.models_client.get(&url);
        if let Ok(key) = self.api_key() {
            req = req.bearer_auth(key);
        }
        let resp = req
            .send()
            .await
            .with_context(|| format!("fetching OpenRouter models from `{url}`"))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!(
                "OpenRouter model list returned {status}: {}",
                trim_body(&body)
            );
        }
        let body: Value = resp.json().await.context("parsing OpenRouter model list")?;
        let data = body
            .get("data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut models = Vec::new();
        for entry in data {
            let Some(id) = entry.get("id").and_then(Value::as_str) else {
                continue;
            };
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            models.push(ModelSuggestion {
                id: id.to_string(),
                name,
            });
        }
        models.sort_by(|a, b| a.id.cmp(&b.id));
        models.dedup_by(|a, b| a.id == b.id);
        Ok(models)
    }

    pub async fn post_chat(&self, body: Value) -> Result<Response> {
        let url = format!("{}/chat/completions", self.base_url);
        let key = self.api_key()?;
        self.chat_client
            .post(&url)
            .bearer_auth(key)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&body)
            .send()
            .await
            .with_context(|| format!("posting chat completion to `{url}`"))
    }
}

pub fn bundled_model_suggestions() -> Vec<ModelSuggestion> {
    let ids = [
        "anthropic/claude-sonnet-4",
        "anthropic/claude-opus-4.1",
        "openai/gpt-5",
        "openai/gpt-5-mini",
        "openai/gpt-5-nano",
        "google/gemini-2.5-pro",
        "google/gemini-2.5-flash",
        "x-ai/grok-4",
        "deepseek/deepseek-chat",
        "deepseek/deepseek-r1",
        "qwen/qwen3-coder",
        "moonshotai/kimi-k2",
        "meta-llama/llama-4-maverick",
    ];
    ids.into_iter()
        .map(|id| ModelSuggestion {
            id: id.to_string(),
            name: None,
        })
        .collect()
}

fn trim_body(body: &str) -> String {
    let mut out: String = body.chars().take(512).collect();
    if body.chars().count() > 512 {
        out.push_str("...");
    }
    out
}
