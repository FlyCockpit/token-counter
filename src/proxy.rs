//! Local OpenAI-compatible proxy server exposing harness aliases as model IDs.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::config::{AliasConfig, OpenRouterConfig, ProxySetup};
use crate::openrouter::OpenRouterClient;
use crate::usage::{TokenUsage, parse_usage, parse_usage_object};

#[derive(Debug, Clone, Default, Serialize)]
pub struct AliasMetrics {
    pub name: String,
    pub requests: u64,
    pub active_requests: u64,
    pub errors: u64,
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub cache_write_tokens: u64,
    pub last_status: String,
    pub last_error: Option<String>,
    pub last_latency_ms: Option<u128>,
}

#[derive(Debug, Clone, Default)]
pub struct MetricsStore {
    inner: Arc<RwLock<BTreeMap<String, AliasMetrics>>>,
}

impl MetricsStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_aliases(&self, aliases: &[AliasConfig]) {
        let mut guard = self.inner.write().expect("metrics lock poisoned");
        let mut next = BTreeMap::new();
        for alias in aliases {
            let existing = guard.remove(&alias.name).unwrap_or_else(|| AliasMetrics {
                name: alias.name.clone(),
                last_status: "idle".to_string(),
                ..AliasMetrics::default()
            });
            next.insert(
                alias.name.clone(),
                AliasMetrics {
                    name: alias.name.clone(),
                    active_requests: 0,
                    ..existing
                },
            );
        }
        *guard = next;
    }

    pub fn rows(&self) -> Vec<AliasMetrics> {
        self.inner
            .read()
            .expect("metrics lock poisoned")
            .values()
            .cloned()
            .collect()
    }

    fn started(&self, alias: &str) {
        self.update(alias, |m| {
            m.requests = m.requests.saturating_add(1);
            m.active_requests = m.active_requests.saturating_add(1);
            m.last_status = "running".to_string();
            m.last_error = None;
        });
    }

    fn success(&self, alias: &str, usage: Option<TokenUsage>, latency_ms: u128) {
        self.update(alias, |m| {
            m.active_requests = m.active_requests.saturating_sub(1);
            m.last_status = "ok".to_string();
            m.last_latency_ms = Some(latency_ms);
            if let Some(usage) = usage {
                m.input_tokens = m.input_tokens.saturating_add(usage.input_tokens);
                m.cached_input_tokens = m
                    .cached_input_tokens
                    .saturating_add(usage.cached_input_tokens);
                m.output_tokens = m.output_tokens.saturating_add(usage.output_tokens);
                m.cache_write_tokens = m
                    .cache_write_tokens
                    .saturating_add(usage.cache_write_tokens);
            }
        });
    }

    fn failed(&self, alias: &str, message: String, latency_ms: Option<u128>) {
        self.update(alias, |m| {
            m.active_requests = m.active_requests.saturating_sub(1);
            m.errors = m.errors.saturating_add(1);
            m.last_status = "error".to_string();
            m.last_error = Some(message);
            m.last_latency_ms = latency_ms;
        });
    }

    fn update<F>(&self, alias: &str, update: F)
    where
        F: FnOnce(&mut AliasMetrics),
    {
        let mut guard = self.inner.write().expect("metrics lock poisoned");
        let row = guard
            .entry(alias.to_string())
            .or_insert_with(|| AliasMetrics {
                name: alias.to_string(),
                last_status: "idle".to_string(),
                ..AliasMetrics::default()
            });
        update(row);
    }
}

pub struct ProxyServers {
    model: Arc<RwLock<String>>,
    aliases: Arc<RwLock<BTreeSet<String>>>,
    shutdowns: Vec<oneshot::Sender<()>>,
    tasks: Vec<JoinHandle<()>>,
}

impl ProxyServers {
    pub fn set_model(&self, model: impl Into<String>) {
        *self.model.write().expect("model lock poisoned") = model.into();
    }

    pub fn set_aliases(&self, aliases: &[AliasConfig]) {
        *self.aliases.write().expect("aliases lock poisoned") = alias_set(aliases);
    }

    pub async fn shutdown(mut self) {
        for tx in self.shutdowns.drain(..) {
            let _ = tx.send(());
        }
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
    }
}

pub async fn start_servers(
    setup: &ProxySetup,
    openrouter: &OpenRouterConfig,
    metrics: MetricsStore,
) -> Result<ProxyServers> {
    crate::config::Config::validate_setup(setup)?;
    metrics.reset_aliases(&setup.aliases);

    let model = Arc::new(RwLock::new(setup.model.clone()));
    let client = OpenRouterClient::new(openrouter)?;
    let addr: SocketAddr = setup
        .listen
        .parse()
        .with_context(|| format!("parsing listen address `{}`", setup.listen))?;
    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding proxy to `{}`", setup.listen))?;

    let aliases = Arc::new(RwLock::new(alias_set(&setup.aliases)));
    let (tx, rx) = oneshot::channel();
    let state = AliasState {
        aliases: aliases.clone(),
        model: model.clone(),
        openrouter: client,
        metrics: metrics.clone(),
    };
    let app = alias_router(state);
    let task = tokio::spawn(async move {
        let result = axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = rx.await;
            })
            .await;
        if let Err(err) = result {
            tracing::warn!(error = %err, "proxy server exited with error");
        }
    });

    Ok(ProxyServers {
        model,
        aliases,
        shutdowns: vec![tx],
        tasks: vec![task],
    })
}

#[derive(Clone)]
struct AliasState {
    aliases: Arc<RwLock<BTreeSet<String>>>,
    model: Arc<RwLock<String>>,
    openrouter: OpenRouterClient,
    metrics: MetricsStore,
}

fn alias_router(state: AliasState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat_completions))
        .with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}

async fn models(State(state): State<AliasState>) -> Json<Value> {
    let model = state.model.read().expect("model lock poisoned").clone();
    let aliases = state.aliases.read().expect("aliases lock poisoned");
    let data = aliases
        .iter()
        .map(|alias| {
            json!({
                "id": alias,
                "object": "model",
                "owned_by": "token-counter",
                "root": model
            })
        })
        .collect::<Vec<_>>();
    Json(json!({
        "object": "list",
        "data": data
    }))
}

async fn chat_completions(State(state): State<AliasState>, Json(body): Json<Value>) -> Response {
    let started = Instant::now();
    let alias = match requested_alias(&body, &state.aliases) {
        Ok(alias) => alias,
        Err((status, message)) => return json_error(status, message),
    };
    state.metrics.started(&alias);

    let model = state.model.read().expect("model lock poisoned").clone();
    let rewritten = match rewrite_chat_request(body, &model, &alias) {
        Ok(value) => value,
        Err(err) => {
            state
                .metrics
                .failed(&alias, err.to_string(), Some(started.elapsed().as_millis()));
            return json_error(StatusCode::BAD_REQUEST, err.to_string());
        }
    };
    let wants_stream = rewritten
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let upstream = match state.openrouter.post_chat(rewritten).await {
        Ok(resp) => resp,
        Err(err) => {
            state
                .metrics
                .failed(&alias, err.to_string(), Some(started.elapsed().as_millis()));
            return json_error(StatusCode::BAD_GATEWAY, err.to_string());
        }
    };

    let status = to_status(upstream.status());
    if !status.is_success() {
        let text = upstream.text().await.unwrap_or_default();
        let message = format!("OpenRouter returned {status}: {}", trim_body(&text));
        state
            .metrics
            .failed(&alias, message.clone(), Some(started.elapsed().as_millis()));
        return json_error(status, message);
    }

    if wants_stream {
        stream_response(state, upstream, started, alias)
    } else {
        json_response(state, upstream, started, alias).await
    }
}

async fn json_response(
    state: AliasState,
    upstream: reqwest::Response,
    started: Instant,
    alias: String,
) -> Response {
    match upstream.json::<Value>().await {
        Ok(value) => {
            let usage = parse_usage(&value);
            state
                .metrics
                .success(&alias, usage, started.elapsed().as_millis());
            Json(value).into_response()
        }
        Err(err) => {
            state
                .metrics
                .failed(&alias, err.to_string(), Some(started.elapsed().as_millis()));
            json_error(
                StatusCode::BAD_GATEWAY,
                format!("parsing OpenRouter JSON response: {err}"),
            )
        }
    }
}

fn stream_response(
    state: AliasState,
    upstream: reqwest::Response,
    started: Instant,
    alias: String,
) -> Response {
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or_else(|| header::HeaderValue::from_static("text/event-stream"));
    let metrics = state.metrics.clone();
    let mut upstream_stream = upstream.bytes_stream();

    let stream: std::pin::Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>> =
        Box::pin(async_stream::stream! {
            let mut pending = String::new();
            let mut usage: Option<TokenUsage> = None;
            while let Some(next) = upstream_stream.next().await {
                match next {
                    Ok(chunk) => {
                        collect_sse_usage(&chunk, &mut pending, &mut usage);
                        yield Ok(chunk);
                    }
                    Err(err) => {
                        metrics.failed(&alias, err.to_string(), Some(started.elapsed().as_millis()));
                        yield Err(std::io::Error::other(err.to_string()));
                        return;
                    }
                }
            }
            metrics.success(&alias, usage, started.elapsed().as_millis());
        });

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache"),
    );
    (headers, Body::from_stream(stream)).into_response()
}

fn requested_alias(
    body: &Value,
    aliases: &RwLock<BTreeSet<String>>,
) -> std::result::Result<String, (StatusCode, String)> {
    let Some(model) = body.get("model").and_then(Value::as_str) else {
        return Err((
            StatusCode::BAD_REQUEST,
            "chat completion body must include a string `model`".to_string(),
        ));
    };
    if aliases
        .read()
        .expect("aliases lock poisoned")
        .contains(model)
    {
        Ok(model.to_string())
    } else {
        Err((
            StatusCode::NOT_FOUND,
            format!("no proxy model alias named `{model}`"),
        ))
    }
}

fn alias_set(aliases: &[AliasConfig]) -> BTreeSet<String> {
    aliases.iter().map(|alias| alias.name.clone()).collect()
}

pub fn rewrite_chat_request(mut body: Value, model: &str, alias: &str) -> Result<Value> {
    let Some(obj) = body.as_object_mut() else {
        bail!("chat completion body must be a JSON object");
    };
    obj.insert("model".to_string(), Value::String(model.to_string()));
    if !obj.contains_key("session_id") {
        obj.insert("session_id".to_string(), Value::String(alias.to_string()));
    }
    if obj.get("stream").and_then(Value::as_bool).unwrap_or(false) {
        let stream_options = obj
            .entry("stream_options".to_string())
            .or_insert_with(|| json!({}));
        if let Some(options) = stream_options.as_object_mut() {
            options.insert("include_usage".to_string(), Value::Bool(true));
        }
    }
    Ok(body)
}

fn collect_sse_usage(chunk: &Bytes, pending: &mut String, usage: &mut Option<TokenUsage>) {
    let text = String::from_utf8_lossy(chunk);
    pending.push_str(&text);
    while let Some(idx) = pending.find('\n') {
        let line: String = pending.drain(..=idx).collect();
        let trimmed = line.trim();
        let Some(data) = trimmed.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(data)
            && let Some(next) =
                parse_usage(&value).or_else(|| value.get("usage").and_then(parse_usage_object))
        {
            *usage = Some(usage.unwrap_or_default().saturating_add(next));
        }
    }
}

fn json_error(status: StatusCode, message: String) -> Response {
    (status, Json(json!({ "error": { "message": message } }))).into_response()
}

fn to_status(status: reqwest::StatusCode) -> StatusCode {
    StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY)
}

fn trim_body(body: &str) -> String {
    let mut out: String = body.chars().take(512).collect();
    if body.chars().count() > 512 {
        out.push_str("...");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rewrite_sets_model_session_and_stream_usage() {
        let value = rewrite_chat_request(
            json!({ "model": "old", "messages": [], "stream": true }),
            "openrouter/model",
            "codex",
        )
        .expect("rewrite");

        assert_eq!(value["model"], "openrouter/model");
        assert_eq!(value["session_id"], "codex");
        assert_eq!(value["stream_options"]["include_usage"], true);
    }

    #[test]
    fn requested_alias_accepts_known_model_ids_only() {
        let aliases = RwLock::new(BTreeSet::from([
            "opencode".to_string(),
            "cockpit".to_string(),
        ]));
        let ok = requested_alias(&json!({ "model": "opencode" }), &aliases).expect("known alias");
        assert_eq!(ok, "opencode");

        let err = requested_alias(&json!({ "model": "missing" }), &aliases).unwrap_err();
        assert_eq!(err.0, StatusCode::NOT_FOUND);
    }

    #[test]
    fn sse_usage_collector_handles_split_lines() {
        let mut pending = String::new();
        let mut usage = None;
        collect_sse_usage(
            &Bytes::from_static(b"data: {\"usage\": {\"prompt_tokens\": 3"),
            &mut pending,
            &mut usage,
        );
        assert!(usage.is_none());
        collect_sse_usage(
            &Bytes::from_static(b", \"completion_tokens\": 4}}\n\n"),
            &mut pending,
            &mut usage,
        );
        let usage = usage.expect("usage");
        assert_eq!(usage.input_tokens, 3);
        assert_eq!(usage.output_tokens, 4);
    }
}
