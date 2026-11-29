// Shared-memory tools: publish, search, get, review (verify/dispute), with provenance.

use super::{BASIC, FnTool, ToolCtx, ToolOut, parse, tool};
use crate::memory::{Publish, Query};
use serde_json::{Value, json};

pub fn tools() -> Vec<FnTool> {
    vec![
        tool(
            "memory_publish",
            "Publish a durable finding to the shared knowledge pool (facts, derivations, code, sources, approaches). Duplicates are detected and the existing id returned. Use supersedes to correct an earlier entry.",
            json!({"type":"object","properties":{"kind":{"type":"string","description":"finding|derivation|code|doc|fact|approach|result|source"},"title":{"type":"string"},"content":{"type":"string"},
                "tags":{"type":"array","items":{"type":"string"}},"confidence":{"type":"number","minimum":0,"maximum":1},"supersedes":{"type":"integer"}},"required":["kind","title","content"]}),
            BASIC,
            false,
            |c, a| Box::pin(publish(c, a)),
        ),
        tool(
            "memory_search",
            "Hybrid semantic + keyword search of the shared knowledge pool. Filter by kind, tag, or source agent.",
            json!({"type":"object","properties":{"query":{"type":"string"},"kind":{"type":"string"},"tag":{"type":"string"},"agent":{"type":"integer"},"limit":{"type":"integer"},"include_superseded":{"type":"boolean"}},"required":["query"]}),
            BASIC,
            true,
            |c, a| Box::pin(search(c, a)),
        ),
        tool(
            "memory_get",
            "Fetch one knowledge entry in full, including review notes.",
            json!({"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]}),
            BASIC,
            true,
            |c, a| Box::pin(get(c, a)),
        ),
        tool(
            "memory_review",
            "Verify or dispute a knowledge entry with a justification. To correct it, memory_publish the fix with supersedes=id.",
            json!({"type":"object","properties":{"id":{"type":"integer"},"action":{"type":"string","enum":["verify","dispute"]},"note":{"type":"string"}},"required":["id","action","note"]}),
            BASIC,
            false,
            |c, a| Box::pin(review(c, a)),
        ),
    ]
}

async fn publish(c: ToolCtx, a: Value) -> ToolOut {
    let tags = a["tags"]
        .as_array()
        .map(|t| {
            t.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if let Some(s) = a["supersedes"].as_u64()
        && c.rt.memory.get(s, None).await.is_none()
    {
        return ToolOut::err(format!("no entry {s} to supersede"));
    }
    let goal = c.agent.state.lock().goal_id;
    let r =
        c.rt.memory
            .publish(Publish {
                kind: a["kind"].as_str().unwrap_or("finding").to_lowercase(),
                title: a["title"].as_str().unwrap_or("").to_string(),
                content: a["content"].as_str().unwrap_or("").to_string(),
                tags,
                source: Some(c.agent.id),
                goal,
                confidence: a["confidence"].as_f64().map(|x| x as f32),
                supersedes: a["supersedes"].as_u64(),
            })
            .await;
    match r.duplicate_of {
        Some(d) => ToolOut::json(
            json!({"id": d, "duplicate": true, "note": "equivalent entry already exists; reuse it"}),
        ),
        None => ToolOut::json(json!({"id": r.id, "duplicate": false})),
    }
}

async fn search(c: ToolCtx, a: Value) -> ToolOut {
    let q: Query = match parse(a) {
        Ok(q) => q,
        Err(e) => return ToolOut::err(e),
    };
    match c.rt.memory.search(q, Some(c.agent.id)).await {
        Ok(rows) => {
            let items: Vec<Value> = rows
                .into_iter()
                .map(|r| json!({"id": r["id"], "kind": r["kind"], "title": r["title"], "content": crate::util::clip(r["content"].as_str().unwrap_or(""), 1200),
                                "source_agent": r["source_agent"], "status": r["status"], "confidence": r["confidence"], "score": r["score"], "tags": r["tags"]}))
                .collect();
            ToolOut::json(json!({"items": items}))
        }
        Err(e) => ToolOut::err(e.to_string()),
    }
}

async fn get(c: ToolCtx, a: Value) -> ToolOut {
    let id = a["id"].as_u64().unwrap_or(0);
    match c.rt.memory.get(id, Some(c.agent.id)).await {
        Some(v) => ToolOut::json(v),
        None => ToolOut::err(format!("no entry {id}")),
    }
}

async fn review(c: ToolCtx, a: Value) -> ToolOut {
    let id = a["id"].as_u64().unwrap_or(0);
    let verify = a["action"].as_str() == Some("verify");
    if c.rt.memory.review(
        id,
        verify,
        a["note"].as_str().unwrap_or(""),
        Some(c.agent.id),
    ) {
        ToolOut::ok(format!(
            "entry {id} marked {}",
            if verify { "verified" } else { "disputed" }
        ))
    } else {
        ToolOut::err(format!("no entry {id}"))
    }
}
