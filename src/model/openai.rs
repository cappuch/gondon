// OpenAI-compatible streaming chat completions provider.

use super::sse::SseReader;
use super::{
    ChatRequest, ChatResponse, Delta, DeltaSink, Message, ModelError, Provider, ToolCall,
    http_error,
};
use crate::config::ProviderCfg;
use async_trait::async_trait;
use serde_json::{Value, json};

pub struct OpenAi {
    http: reqwest::Client,
    url: String,
    key: Option<String>,
}

impl OpenAi {
    pub fn new(http: reqwest::Client, cfg: &ProviderCfg, key: Option<String>) -> Self {
        let base = if cfg.base_url.is_empty() {
            "https://api.openai.com/v1"
        } else {
            cfg.base_url.trim_end_matches('/')
        };
        Self {
            http,
            url: format!("{base}/chat/completions"),
            key,
        }
    }
}

fn wire_messages(msgs: &[Message]) -> Vec<Value> {
    msgs.iter()
        .map(|m| match m {
            Message::System { text } => json!({"role": "system", "content": text}),
            Message::User { text } => json!({"role": "user", "content": text}),
            Message::Assistant { text, tool_calls } => {
                let mut v = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
                if !tool_calls.is_empty() {
                    v["tool_calls"] = tool_calls
                        .iter()
                        .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.args.to_string()}}))
                        .collect();
                }
                v
            }
            Message::Tool { call_id, text, .. } => json!({"role": "tool", "tool_call_id": call_id, "content": text}),
        })
        .collect()
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    args: String,
}

#[async_trait]
impl Provider for OpenAi {
    async fn chat(
        &self,
        req: &ChatRequest<'_>,
        on_delta: DeltaSink<'_>,
    ) -> Result<ChatResponse, ModelError> {
        let mut body = json!({
            "model": req.model,
            "messages": wire_messages(req.messages),
            "stream": true,
            "stream_options": {"include_usage": true},
            "max_tokens": req.max_tokens,
        });
        for (k, v) in req.extra {
            body[k] = v.clone();
        }
        if !req.tools.is_empty() {
            body["tools"] = req
                .tools
                .iter()
                .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.schema}}))
                .collect();
        }
        let mut rb = self.http.post(&self.url).json(&body);
        if let Some(k) = &self.key {
            rb = rb.bearer_auth(k);
        }
        let resp = rb
            .send()
            .await
            .map_err(|e| ModelError::Retryable(e.to_string()))?;
        if !resp.status().is_success() {
            let s = resp.status();
            return Err(http_error(s, resp.text().await.unwrap_or_default()));
        }
        let mut sse = SseReader::new(resp);
        let mut out = ChatResponse::default();
        let mut calls: Vec<PartialCall> = Vec::new();
        while let Some(data) = sse.next().await? {
            if data.trim() == "[DONE]" {
                break;
            }
            let Ok(v) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            if let Some(err) = v.get("error") {
                return Err(ModelError::Retryable(err.to_string()));
            }
            if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
                out.usage.input_tokens = u["prompt_tokens"].as_u64().unwrap_or(0);
                out.usage.output_tokens = u["completion_tokens"].as_u64().unwrap_or(0);
            }
            if let Some(f) = v
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
            {
                out.stop = f.to_string();
            }
            let Some(delta) = v.pointer("/choices/0/delta") else {
                continue;
            };
            // Some gateways send content as typed parts (Mistral-style); only "text" parts are answer text.
            let parts: Vec<&str> = match &delta["content"] {
                Value::String(s) => vec![s.as_str()],
                Value::Array(a) => a
                    .iter()
                    .filter(|p| p["type"] == "text")
                    .filter_map(|p| p["text"].as_str())
                    .collect(),
                _ => vec![],
            };
            for t in parts.into_iter().filter(|t| !t.is_empty()) {
                out.text.push_str(t);
                on_delta(Delta::Text(t));
            }
            if let Some(r) = delta["reasoning_content"]
                .as_str()
                .or_else(|| delta["reasoning"].as_str())
                .filter(|r| !r.is_empty())
            {
                on_delta(Delta::Reasoning(r));
            }
            if let Some(tcs) = delta["tool_calls"].as_array() {
                for tc in tcs {
                    let idx = tc["index"].as_u64().unwrap_or(calls.len() as u64) as usize;
                    if calls.len() <= idx {
                        calls.resize_with(idx + 1, PartialCall::default);
                    }
                    let c = &mut calls[idx];
                    if let Some(id) = tc["id"].as_str() {
                        c.id = id.to_string();
                    }
                    if let Some(n) = tc.pointer("/function/name").and_then(Value::as_str) {
                        c.name.push_str(n);
                    }
                    if let Some(a) = tc.pointer("/function/arguments").and_then(Value::as_str) {
                        c.args.push_str(a);
                    }
                }
            }
        }
        out.tool_calls = calls
            .into_iter()
            .enumerate()
            .filter(|(_, c)| !c.name.is_empty())
            .map(|(i, c)| ToolCall {
                id: if c.id.is_empty() {
                    format!("call_{i}")
                } else {
                    c.id
                },
                name: c.name,
                args: parse_args(&c.args),
            })
            .collect();
        Ok(out)
    }
}

/// Parses tool-call argument JSON; malformed input is kept as a string so the tool reports a schema error.
pub(super) fn parse_args(s: &str) -> Value {
    if s.trim().is_empty() {
        return json!({});
    }
    serde_json::from_str(s).unwrap_or_else(|_| json!({"__invalid_json": s}))
}
