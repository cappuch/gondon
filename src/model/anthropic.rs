// Anthropic Messages API streaming provider.

use super::openai::parse_args;
use super::sse::SseReader;
use super::{
    ChatRequest, ChatResponse, Delta, DeltaSink, Message, ModelError, Provider, ToolCall,
    http_error,
};
use crate::config::ProviderCfg;
use async_trait::async_trait;
use serde_json::{Value, json};

pub struct Anthropic {
    http: reqwest::Client,
    url: String,
    key: Option<String>,
}

impl Anthropic {
    pub fn new(http: reqwest::Client, cfg: &ProviderCfg, key: Option<String>) -> Self {
        let base = if cfg.base_url.is_empty() {
            "https://api.anthropic.com"
        } else {
            cfg.base_url.trim_end_matches('/')
        };
        Self {
            http,
            url: format!("{base}/v1/messages"),
            key,
        }
    }
}

/// Anthropic requires strictly alternating user/assistant turns; consecutive same-role blocks are merged.
fn wire(msgs: &[Message]) -> (String, Vec<Value>) {
    let mut system = String::new();
    let mut out: Vec<(&'static str, Vec<Value>)> = Vec::new();
    let mut push = |role: &'static str, block: Value| match out.last_mut() {
        Some((r, blocks)) if *r == role => blocks.push(block),
        _ => out.push((role, vec![block])),
    };
    for m in msgs {
        match m {
            Message::System { text } => {
                if !system.is_empty() {
                    system.push_str("\n\n");
                }
                system.push_str(text);
            }
            Message::User { text } => push("user", json!({"type": "text", "text": text})),
            Message::Assistant { text, tool_calls } => {
                if !text.is_empty() {
                    push("assistant", json!({"type": "text", "text": text}));
                }
                for c in tool_calls {
                    let input = if c.args.is_object() {
                        c.args.clone()
                    } else {
                        json!({})
                    };
                    push(
                        "assistant",
                        json!({"type": "tool_use", "id": c.id, "name": c.name, "input": input}),
                    );
                }
            }
            Message::Tool {
                call_id,
                text,
                is_error,
                ..
            } => push(
                "user",
                json!({"type": "tool_result", "tool_use_id": call_id, "content": text, "is_error": is_error}),
            ),
        }
    }
    let msgs = out
        .into_iter()
        .map(|(role, content)| json!({"role": role, "content": content}))
        .collect();
    (system, msgs)
}

enum Block {
    Text,
    Tool {
        id: String,
        name: String,
        json: String,
    },
    Other,
}

#[async_trait]
impl Provider for Anthropic {
    async fn chat(
        &self,
        req: &ChatRequest<'_>,
        on_delta: DeltaSink<'_>,
    ) -> Result<ChatResponse, ModelError> {
        let (system, messages) = wire(req.messages);
        let mut body = json!({"model": req.model, "max_tokens": req.max_tokens, "messages": messages, "stream": true});
        for (k, v) in req.extra {
            body[k] = v.clone();
        }
        if !system.is_empty() {
            body["system"] = json!(system);
        }
        if !req.tools.is_empty() {
            body["tools"] = req
                .tools
                .iter()
                .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema}))
                .collect();
        }
        let mut rb = self
            .http
            .post(&self.url)
            .header("anthropic-version", "2023-06-01")
            .json(&body);
        if let Some(k) = &self.key {
            rb = rb.header("x-api-key", k);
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
        let mut blocks: Vec<Block> = Vec::new();
        while let Some(data) = sse.next().await? {
            let Ok(v) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            match v["type"].as_str().unwrap_or("") {
                "message_start" => {
                    let u = &v["message"]["usage"];
                    out.usage.input_tokens = u["input_tokens"].as_u64().unwrap_or(0)
                        + u["cache_read_input_tokens"].as_u64().unwrap_or(0)
                        + u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                }
                "content_block_start" => {
                    let b = &v["content_block"];
                    blocks.push(match b["type"].as_str() {
                        Some("text") => Block::Text,
                        Some("tool_use") => Block::Tool {
                            id: b["id"].as_str().unwrap_or_default().into(),
                            name: b["name"].as_str().unwrap_or_default().into(),
                            json: String::new(),
                        },
                        _ => Block::Other,
                    });
                }
                "content_block_delta" => {
                    let d = &v["delta"];
                    match (blocks.last_mut(), d["type"].as_str()) {
                        (Some(Block::Text), Some("text_delta")) => {
                            let t = d["text"].as_str().unwrap_or("");
                            out.text.push_str(t);
                            on_delta(Delta::Text(t));
                        }
                        (_, Some("thinking_delta")) => {
                            on_delta(Delta::Reasoning(d["thinking"].as_str().unwrap_or("")));
                        }
                        (Some(Block::Tool { json, .. }), Some("input_json_delta")) => {
                            json.push_str(d["partial_json"].as_str().unwrap_or(""))
                        }
                        _ => {}
                    }
                }
                "message_delta" => {
                    out.usage.output_tokens = v["usage"]["output_tokens"].as_u64().unwrap_or(0);
                    out.stop = match v["delta"]["stop_reason"].as_str() {
                        Some("max_tokens") => "length".into(),
                        Some(s) => s.into(),
                        None => out.stop.clone(),
                    };
                }
                "error" => return Err(ModelError::Retryable(v["error"].to_string())),
                _ => {}
            }
        }
        out.tool_calls = blocks
            .into_iter()
            .filter_map(|b| match b {
                Block::Tool { id, name, json } => Some(ToolCall {
                    id,
                    name,
                    args: parse_args(&json),
                }),
                _ => None,
            })
            .collect();
        Ok(out)
    }
}
