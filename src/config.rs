// Gondon configuration: providers, model roles, limits, tool policy, memory. Loaded from TOML.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    pub bind: String,
    pub data_dir: PathBuf,
    pub workspace: PathBuf,
    pub providers: Vec<ProviderCfg>,
    pub models: ModelsCfg,
    pub limits: Limits,
    pub tools: ToolsCfg,
    pub memory: MemoryCfg,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:7777".into(),
            data_dir: "gondon-data".into(),
            workspace: "workspace".into(),
            providers: vec![ProviderCfg::scripted()],
            models: ModelsCfg::default(),
            limits: Limits::default(),
            tools: ToolsCfg::default(),
            memory: MemoryCfg::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    /// Any OpenAI-compatible `/chat/completions` endpoint (OpenAI, OpenRouter, Groq, Ollama, vLLM, llama.cpp...).
    Openai,
    /// Anthropic Messages API.
    Anthropic,
    /// Deterministic in-process driver for benchmarks and tests. Not an LLM.
    Scripted,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ProviderCfg {
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    /// Environment variable holding the API key.
    pub api_key_env: Option<String>,
    /// Max simultaneous in-flight requests to this provider (independent of agent count).
    pub max_concurrency: usize,
    pub timeout_s: u64,
    pub max_retries: u32,
    /// Per-model pricing and context window, keyed by model id.
    pub models: HashMap<String, ModelInfo>,
    /// Scripted provider only: simulated model latency.
    pub latency_ms: u64,
    /// User-Agent sent to this provider. Some gateways sit behind Cloudflare bot rules that challenge
    /// unknown agents from datacenter IPs; set a browser UA here if requests get a "Just a moment..." 403.
    pub user_agent: String,
}

impl Default for ProviderCfg {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: ProviderKind::Openai,
            base_url: String::new(),
            api_key_env: None,
            max_concurrency: 16,
            timeout_s: 180,
            max_retries: 3,
            models: HashMap::new(),
            latency_ms: 50,
            user_agent: concat!(
                "gondon/",
                env!("CARGO_PKG_VERSION"),
                " (+https://github.com/cappuch/gondon)"
            )
            .into(),
        }
    }
}

impl ProviderCfg {
    pub fn scripted() -> Self {
        Self {
            name: "scripted".into(),
            kind: ProviderKind::Scripted,
            max_concurrency: 1024,
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct ModelInfo {
    /// USD per million input tokens.
    pub input_per_mtok: f64,
    /// USD per million output tokens.
    pub output_per_mtok: f64,
    pub context_tokens: Option<usize>,
    pub max_output_tokens: Option<u32>,
    /// Extra request-body fields merged into every request for this model, e.g. `reasoning_effort = "low"`.
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct ModelsCfg {
    /// "provider/model"
    pub orchestrator: String,
    pub subagent: String,
    /// Optional complexity tiers for subagents; `spawn_agents` picks by `complexity`.
    pub tiers: Tiers,
    /// Models tried in order when the primary exhausts its retries.
    pub failover: Vec<String>,
}

impl Default for ModelsCfg {
    fn default() -> Self {
        Self {
            orchestrator: "scripted/orchestrator".into(),
            subagent: "scripted/worker".into(),
            tiers: Tiers::default(),
            failover: vec![],
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Tiers {
    pub low: Option<String>,
    pub medium: Option<String>,
    pub high: Option<String>,
}

/// Runtime-adjustable limits.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Limits {
    /// Agents executing a turn at once (model wait included). Provider concurrency caps requests separately.
    pub max_active: usize,
    /// Registered agents, all states.
    pub max_agents: usize,
    /// Max hierarchy depth below the orchestrator (orchestrator = 0).
    pub max_depth: u8,
    /// Max direct children per subagent. The orchestrator is bounded by `max_agents` only.
    pub max_children: usize,
    /// Model turns per agent attempt. 0 = unlimited.
    pub max_turns: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_active: 64,
            max_agents: 1000,
            max_depth: 4,
            max_children: 16,
            max_turns: 40,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct ToolsCfg {
    pub shell_orchestrator: Policy,
    pub shell_subagent: Policy,
    pub file_write_subagent: Policy,
    pub network_subagent: Policy,
    /// Wrap shell commands in an OS sandbox (macOS sandbox-exec, Linux bwrap if installed, Windows job object + low-integrity token).
    pub shell_sandbox: bool,
    /// Allow network inside sandboxed shell.
    pub shell_network: bool,
    pub shell_timeout_s: u64,
    pub output_chars: usize,
    pub fetch_max_bytes: usize,
    /// Permit fetching private/loopback addresses.
    pub fetch_allow_private: bool,
    pub context_tokens: usize,
    pub mailbox_capacity: usize,
}

impl Default for ToolsCfg {
    fn default() -> Self {
        Self {
            shell_orchestrator: Policy::Ask,
            shell_subagent: Policy::Ask,
            file_write_subagent: Policy::Allow,
            network_subagent: Policy::Allow,
            shell_sandbox: true,
            shell_network: false,
            shell_timeout_s: 120,
            output_chars: 12_000,
            fetch_max_bytes: 4 << 20,
            fetch_allow_private: false,
            context_tokens: 32_000,
            mailbox_capacity: 64,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct MemoryCfg {
    /// Directory of a Model2Vec static model (model.safetensors + tokenizer.json). None = built-in hashed embedder.
    pub model_dir: Option<PathBuf>,
    pub hash_dim: usize,
    /// Cosine similarity at or above which a same-kind entry counts as a duplicate.
    pub dedup_threshold: f32,
    /// Unverified entries older than this are purged. 0 = keep forever.
    pub retention_days: u32,
    pub max_entries: usize,
}

impl Default for MemoryCfg {
    fn default() -> Self {
        Self {
            model_dir: None,
            hash_dim: 384,
            dedup_threshold: 0.97,
            retention_days: 0,
            max_entries: 200_000,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        Ok(toml::from_str(&text)?)
    }
}

/// Split "provider/model" (model may itself contain slashes).
pub fn split_model_ref(r: &str) -> (&str, &str) {
    r.split_once('/').unwrap_or((r, ""))
}
