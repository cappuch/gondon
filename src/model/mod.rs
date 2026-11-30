// Provider-agnostic model interface, plus the router that applies concurrency, retries, failover and cost accounting.

mod anthropic;
mod openai;
pub mod scripted;
mod sse;

use crate::config::{Config, ModelInfo, ProviderCfg, ProviderKind, split_model_ref};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase")]
pub enum Message {
    System {
        text: String,
    },
    User {
        text: String,
    },
    Assistant {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tool_calls: Vec<ToolCall>,
    },
    Tool {
        call_id: String,
        name: String,
        text: String,
        is_error: bool,
    },
}

impl Message {
    /// Rough token estimate (4 chars/token), used only for context trimming.
    pub fn est_tokens(&self) -> usize {
        let n = match self {
            Message::System { text } | Message::User { text } => text.len(),
            Message::Assistant { text, tool_calls } => {
                text.len()
                    + tool_calls
                        .iter()
                        .map(|c| c.name.len() + c.args.to_string().len())
                        .sum::<usize>()
            }
            Message::Tool { text, .. } => text.len(),
        };
        n / 4 + 4
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
}

impl Usage {
    pub fn add(&mut self, o: &Usage) {
        self.input_tokens += o.input_tokens;
        self.output_tokens += o.output_tokens;
        self.cost_usd += o.cost_usd;
    }
}

pub struct ChatRequest<'a> {
    pub model: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    pub max_tokens: u32,
    pub extra: &'a serde_json::Map<String, Value>,
}

#[derive(Debug, Default)]
pub struct ChatResponse {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
    /// Provider stop reason ("stop", "tool_calls", "length", ...), when reported.
    pub stop: String,
}

#[derive(Debug)]
pub enum ModelError {
    Cancelled,
    /// Transient (429, 5xx, network); retried.
    Retryable(String),
    Fatal(String),
}

impl std::fmt::Display for ModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ModelError::Cancelled => write!(f, "cancelled"),
            ModelError::Retryable(m) => write!(f, "retryable: {m}"),
            ModelError::Fatal(m) => write!(f, "{m}"),
        }
    }
}

/// A streamed fragment: answer text, or the model's reasoning (shown live, never stored in history).
pub enum Delta<'a> {
    Text(&'a str),
    Reasoning(&'a str),
}

pub type DeltaSink<'a> = &'a mut (dyn FnMut(Delta<'_>) + Send);

#[async_trait]
pub trait Provider: Send + Sync {
    /// Streams one completion. Text deltas go to `on_delta`; the full response is returned.
    async fn chat(
        &self,
        req: &ChatRequest<'_>,
        on_delta: DeltaSink<'_>,
    ) -> Result<ChatResponse, ModelError>;
}

struct Slot {
    provider: Arc<dyn Provider>,
    sem: Arc<Semaphore>,
    /// Current concurrency target; `sem` is resized toward it by `set_concurrency`.
    limit: std::sync::atomic::AtomicUsize,
    cfg: ProviderCfg,
}

#[derive(Default)]
pub struct UsageCounters {
    pub requests: AtomicU64,
    pub inflight: AtomicU64,
    pub input_tokens: AtomicU64,
    pub output_tokens: AtomicU64,
    /// Micro-dollars.
    pub cost_micro: AtomicU64,
    pub errors: AtomicU64,
}

pub struct ModelRouter {
    slots: HashMap<String, Slot>,
    failover: Vec<String>,
    pub usage: UsageCounters,
}

impl ModelRouter {
    pub fn new(cfg: &Config, scripted_hooks: Option<Arc<dyn Provider>>) -> anyhow::Result<Self> {
        let mut slots = HashMap::new();
        for p in &cfg.providers {
            let key = p.api_key_env.as_ref().and_then(|k| std::env::var(k).ok());
            // One client per provider: each carries its own User-Agent.
            let http = reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .user_agent(&p.user_agent)
                .build()?;
            let provider: Arc<dyn Provider> = match p.kind {
                ProviderKind::Openai => Arc::new(openai::OpenAi::new(http.clone(), p, key)),
                ProviderKind::Anthropic => {
                    Arc::new(anthropic::Anthropic::new(http.clone(), p, key))
                }
                ProviderKind::Scripted => match &scripted_hooks {
                    Some(h) => h.clone(),
                    None => Arc::new(scripted::Scripted::new(p.latency_ms)),
                },
            };
            let n = p.max_concurrency.max(1);
            slots.insert(
                p.name.clone(),
                Slot {
                    provider,
                    sem: Arc::new(Semaphore::new(n)),
                    limit: n.into(),
                    cfg: p.clone(),
                },
            );
        }
        for r in [&cfg.models.orchestrator, &cfg.models.subagent] {
            let (p, _) = split_model_ref(r);
            anyhow::ensure!(slots.contains_key(p), "model {r}: unknown provider {p}");
        }
        Ok(Self {
            slots,
            failover: cfg.models.failover.clone(),
            usage: UsageCounters::default(),
        })
    }

    pub fn model_info(&self, model_ref: &str) -> ModelInfo {
        let (p, m) = split_model_ref(model_ref);
        self.slots
            .get(p)
            .and_then(|s| s.cfg.models.get(m))
            .cloned()
            .unwrap_or_default()
    }

    pub fn known(&self, model_ref: &str) -> bool {
        self.slots.contains_key(split_model_ref(model_ref).0)
    }

    /// Current in-flight request limit per provider.
    pub fn concurrency(&self) -> std::collections::BTreeMap<String, usize> {
        self.slots
            .iter()
            .map(|(k, s)| (k.clone(), s.limit.load(Ordering::Relaxed)))
            .collect()
    }

    /// Resizes a provider's in-flight limit live. Growing adds permits at once; shrinking reclaims
    /// permits as running requests finish, so nothing in flight is cut off. Returns the applied value.
    pub fn set_concurrency(&self, provider: &str, n: usize) -> Option<usize> {
        let slot = self.slots.get(provider)?;
        let n = n.clamp(1, 4096);
        let old = slot.limit.swap(n, Ordering::SeqCst);
        if n > old {
            slot.sem.add_permits(n - old);
        } else if n < old {
            let sem = slot.sem.clone();
            tokio::spawn(async move {
                if let Ok(p) = sem.acquire_many_owned((old - n) as u32).await {
                    p.forget();
                }
            });
        }
        Some(n)
    }

    /// Runs a request against `model_ref`, retrying transient errors with backoff, then each failover model.
    /// Returns the response plus the model that served it.
    pub async fn chat(
        &self,
        model_ref: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        on_delta: DeltaSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<(ChatResponse, String), ModelError> {
        let mut last = ModelError::Fatal("no model".into());
        let chain = std::iter::once(model_ref).chain(
            self.failover
                .iter()
                .map(String::as_str)
                .filter(|m| *m != model_ref),
        );
        for mref in chain {
            match self.chat_one(mref, messages, tools, on_delta, cancel).await {
                Ok(r) => return Ok((r, mref.to_string())),
                Err(ModelError::Cancelled) => return Err(ModelError::Cancelled),
                Err(e) => {
                    tracing::warn!(model = mref, error = %e, "model failed, trying failover");
                    last = e;
                }
            }
        }
        Err(last)
    }

    async fn chat_one(
        &self,
        model_ref: &str,
        messages: &[Message],
        tools: &[ToolSpec],
        on_delta: DeltaSink<'_>,
        cancel: &CancellationToken,
    ) -> Result<ChatResponse, ModelError> {
        let (pname, model) = split_model_ref(model_ref);
        let slot = self
            .slots
            .get(pname)
            .ok_or_else(|| ModelError::Fatal(format!("unknown provider {pname}")))?;
        let info = slot.cfg.models.get(model).cloned().unwrap_or_default();
        let req = ChatRequest {
            model,
            messages,
            tools,
            max_tokens: info.max_output_tokens.unwrap_or(4096),
            extra: &info.extra,
        };
        let mut attempt = 0u32;
        loop {
            let permit = tokio::select! {
                p = slot.sem.acquire() => p.expect("semaphore closed"),
                _ = cancel.cancelled() => return Err(ModelError::Cancelled),
            };
            self.usage.requests.fetch_add(1, Ordering::Relaxed);
            self.usage.inflight.fetch_add(1, Ordering::Relaxed);
            let timeout = Duration::from_secs(slot.cfg.timeout_s.max(1));
            let res = tokio::select! {
                r = tokio::time::timeout(timeout, slot.provider.chat(&req, on_delta)) =>
                    r.unwrap_or_else(|_| Err(ModelError::Retryable("timeout".into()))),
                _ = cancel.cancelled() => Err(ModelError::Cancelled),
            };
            self.usage.inflight.fetch_sub(1, Ordering::Relaxed);
            drop(permit);
            match res {
                Ok(mut r) => {
                    r.usage.cost_usd = r.usage.input_tokens as f64 * info.input_per_mtok / 1e6
                        + r.usage.output_tokens as f64 * info.output_per_mtok / 1e6;
                    self.usage
                        .input_tokens
                        .fetch_add(r.usage.input_tokens, Ordering::Relaxed);
                    self.usage
                        .output_tokens
                        .fetch_add(r.usage.output_tokens, Ordering::Relaxed);
                    self.usage
                        .cost_micro
                        .fetch_add((r.usage.cost_usd * 1e6) as u64, Ordering::Relaxed);
                    return Ok(r);
                }
                Err(ModelError::Retryable(m)) if attempt < slot.cfg.max_retries => {
                    self.usage.errors.fetch_add(1, Ordering::Relaxed);
                    attempt += 1;
                    let backoff = Duration::from_millis(500 * (1 << attempt.min(6)) as u64);
                    tracing::debug!(model = model_ref, attempt, error = %m, "retrying");
                    tokio::select! {
                        _ = tokio::time::sleep(backoff) => {}
                        _ = cancel.cancelled() => return Err(ModelError::Cancelled),
                    }
                }
                Err(e) => {
                    self.usage.errors.fetch_add(1, Ordering::Relaxed);
                    return Err(e);
                }
            }
        }
    }
}

/// Classifies an HTTP status into retryable vs fatal.
pub(crate) fn http_error(status: reqwest::StatusCode, body: String) -> ModelError {
    let detail = if body.contains("challenges.cloudflare.com")
        || body.contains("<title>Just a moment")
    {
        "blocked by the provider's Cloudflare bot challenge before reaching the API (typically the server's IP, \
         e.g. a cloud/datacenter range, is challenged); allowlist this IP at the provider or route through a proxy"
            .to_string()
    } else if body.trim_start().starts_with('<') {
        // An HTML error page from a proxy/CDN: keep the title, drop the markup.
        let title = body
            .split("<title>")
            .nth(1)
            .and_then(|t| t.split("</title>").next())
            .unwrap_or("HTML error page");
        format!("non-API HTML response: {}", title.trim())
    } else {
        crate::util::clip(&body, 800).to_string()
    };
    let msg = format!("HTTP {status}: {detail}");
    if status.as_u16() == 429 || status.as_u16() == 408 || status.is_server_error() {
        ModelError::Retryable(msg)
    } else {
        ModelError::Fatal(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn concurrency_resizes_live_without_cutting_inflight() {
        let r = ModelRouter::new(&Config::default(), None).unwrap();
        let slot = &r.slots["scripted"];
        let start = slot.sem.available_permits();
        // Two requests in flight, then shrink to 3: permits come back only as those finish.
        let held = slot.sem.clone().acquire_many_owned(2).await.unwrap();
        assert_eq!(r.set_concurrency("scripted", 3), Some(3));
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            slot.sem.available_permits(),
            1,
            "shrink reclaims only free permits first (start {start})"
        );
        drop(held);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(slot.sem.available_permits(), 3);
        // Growing is immediate.
        r.set_concurrency("scripted", 128);
        assert_eq!(slot.sem.available_permits(), 128);
        assert_eq!(r.concurrency()["scripted"], 128);
        assert_eq!(r.set_concurrency("nope", 5), None);
    }
}
