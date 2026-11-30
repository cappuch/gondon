// Coordination tools: spawning, discovery, IRC messaging, progress/completion, supervision.

use super::{BASIC, FnTool, ToolCtx, ToolOut, parse, tool};
use crate::agent::{AgentId, ORCHESTRATOR, perm};
use crate::irc::MailKind;
use crate::runtime::{SpawnSpec, hist_item};
use crate::store::json_rows;
use serde::Deserialize;
use serde_json::{Value, json};

pub fn tools() -> Vec<FnTool> {
    let mut orch = vec![
        tool(
            "interrupt_agent",
            "Stop an agent's current turn. Optional note is delivered as steering for its next turn. Subagents may target their own descendants only.",
            json!({"type":"object","properties":{"id":{"type":"integer"},"note":{"type":"string"}},"required":["id"]}),
            perm::SUPERVISE,
            false,
            |c, a| Box::pin(interrupt(c, a)),
        ),
        tool(
            "terminate_agent",
            "Cancel an agent and its whole subtree; its parent is notified.",
            json!({"type":"object","properties":{"id":{"type":"integer"},"reason":{"type":"string"}},"required":["id","reason"]}),
            perm::SUPERVISE,
            false,
            |c, a| Box::pin(terminate(c, a)),
        ),
        tool(
            "set_priority",
            "Change an agent's scheduling priority (0-255, higher runs first).",
            json!({"type":"object","properties":{"id":{"type":"integer"},"priority":{"type":"integer","minimum":0,"maximum":255}},"required":["id","priority"]}),
            perm::SUPERVISE,
            true,
            |c, a| Box::pin(set_priority(c, a)),
        ),
        tool(
            "update_goal",
            "Modify a goal: title, criteria, priority, deadline_s (from now), or add dependencies. The owning agent is told.",
            json!({"type":"object","properties":{"goal_id":{"type":"integer"},"title":{"type":"string"},"criteria":{"type":"string"},"priority":{"type":"integer"},"deadline_s":{"type":"integer"},"add_deps":{"type":"array","items":{"type":"integer"}}},"required":["goal_id"]}),
            perm::SUPERVISE,
            false,
            |c, a| Box::pin(update_goal(c, a)),
        ),
    ];
    for t in &mut orch[2..] {
        t.roles = super::Roles::Orchestrator;
    }
    let mut v = vec![
        tool(
            "spawn_agents",
            "Create subagents in one batch. Each gets its own goal under yours. Results arrive as mail once all your children report; end your turn to wait. depends_on lists goal ids that must complete first (their results are handed over).",
            json!({"type":"object","properties":{"agents":{"type":"array","items":{"type":"object","properties":{
                "name":{"type":"string"},"objective":{"type":"string"},"criteria":{"type":"string","description":"explicit completion criteria"},
                "complexity":{"type":"string","enum":["low","medium","high"]},"model":{"type":"string","description":"provider/model override"},
                "priority":{"type":"integer"},"depends_on":{"type":"array","items":{"type":"integer"}},"deadline_s":{"type":"integer"},
                "channels":{"type":"array","items":{"type":"string"}},"permissions":{"type":"array","items":{"type":"string","enum":["spawn","shell","file_write","network","supervise"]}},
                "max_retries":{"type":"integer"}},"required":["objective"]}}},"required":["agents"]}),
            perm::SPAWN,
            false,
            |c, a| Box::pin(spawn(c, a)),
        ),
        tool(
            "list_agents",
            "Discover agents: filter by status (or 'active'), text query over name/objective, or parent id. Returns compact summaries.",
            json!({"type":"object","properties":{"status":{"type":"string"},"query":{"type":"string"},"parent":{"type":"integer"},"offset":{"type":"integer"},"limit":{"type":"integer"}}}),
            BASIC,
            true,
            |c, a| Box::pin(list_agents(c, a)),
        ),
        tool(
            "agent_info",
            "Inspect one agent: objective, status, activity, result, children; the orchestrator and ancestors also see its recent conversation.",
            json!({"type":"object","properties":{"id":{"type":"integer"},"history":{"type":"integer","description":"recent messages to include (supervisors only)"}},"required":["id"]}),
            BASIC,
            true,
            |c, a| Box::pin(agent_info(c, a)),
        ),
        tool(
            "send_message",
            "Send mail. to: agent id, 'parent', '#channel', or '*' (broadcast, orchestrator only). kind: dm (default), help, handoff, status, progress, announce.",
            json!({"type":"object","properties":{"to":{"type":"string"},"text":{"type":"string"},"kind":{"type":"string","enum":["dm","help","handoff","status","progress","announce"]}},"required":["to","text"]}),
            BASIC,
            false,
            |c, a| Box::pin(send_message(c, a)),
        ),
        tool(
            "join_channel",
            "Join (or create) a #channel to receive its messages; optional topic.",
            json!({"type":"object","properties":{"name":{"type":"string"},"topic":{"type":"string"}},"required":["name"]}),
            BASIC,
            true,
            |c, a| Box::pin(join_channel(c, a)),
        ),
        tool(
            "leave_channel",
            "Leave a #channel.",
            json!({"type":"object","properties":{"name":{"type":"string"}},"required":["name"]}),
            BASIC,
            true,
            |c, a| Box::pin(leave_channel(c, a)),
        ),
        tool(
            "list_channels",
            "List channels with topics and members.",
            json!({"type":"object","properties":{}}),
            BASIC,
            true,
            |c, _| Box::pin(async move { ToolOut::json(json!({"items": c.rt.channels.list()})) }),
        ),
        tool(
            "report_progress",
            "Report progress (0-1) and a short note on your goal; your parent sees it without being woken.",
            json!({"type":"object","properties":{"progress":{"type":"number"},"note":{"type":"string"}},"required":["progress","note"]}),
            BASIC,
            false,
            |c, a| Box::pin(report_progress(c, a)),
        ),
        tool(
            "complete_task",
            "Finish your goal: concise summary plus a structured result meeting the completion criteria. Ends your work.",
            json!({"type":"object","properties":{"summary":{"type":"string"},"result":{}},"required":["summary"]}),
            BASIC,
            false,
            |_, a| Box::pin(async move { complete(a) }),
        ),
        tool(
            "wait",
            "End your turn and sleep for `seconds` (1-3600) to monitor running work. You wake early on DMs, help requests, steering, or when all your children have reported; otherwise the timer wakes you with a status report of your whole subtree. Use instead of polling.",
            json!({"type":"object","properties":{"seconds":{"type":"integer","minimum":1,"maximum":3600},"reason":{"type":"string"}},"required":["seconds"]}),
            BASIC,
            true,
            |c, a| Box::pin(wait(c, a)),
        ),
        tool(
            "fail_task",
            "Give up on your goal with a reason (parent is notified).",
            json!({"type":"object","properties":{"reason":{"type":"string"}},"required":["reason"]}),
            BASIC,
            false,
            |_, a| {
                Box::pin(async move {
                    let reason = a["reason"].as_str().unwrap_or("unspecified").to_string();
                    ToolOut {
                        text: "goal marked failed".into(),
                        is_error: false,
                        finish: Some(super::Finish::Fail(reason)),
                    }
                })
            },
        ),
    ];
    for t in &mut v {
        if matches!(
            t.spec.name,
            "complete_task" | "fail_task" | "report_progress"
        ) {
            t.roles = super::Roles::Subagent;
        }
    }
    v.extend(orch);
    v
}

async fn spawn(c: ToolCtx, a: Value) -> ToolOut {
    #[derive(Deserialize)]
    struct A {
        agents: Vec<SpawnSpec>,
    }
    let a: A = match parse(a) {
        Ok(a) => a,
        Err(e) => return ToolOut::err(e),
    };
    match c.rt.spawn(&c.agent, a.agents) {
        Ok(v) => ToolOut::json(json!({"spawned": v})),
        Err(e) => ToolOut::err(e),
    }
}

async fn list_agents(c: ToolCtx, a: Value) -> ToolOut {
    let limit = a["limit"].as_u64().unwrap_or(20).min(100) as usize;
    let offset = a["offset"].as_u64().unwrap_or(0) as usize;
    let parent = a["parent"].as_u64().map(|p| p as AgentId);
    let (total, items) = c.rt.registry.list(
        a["status"].as_str(),
        a["query"].as_str(),
        parent,
        offset,
        limit,
    );
    let items: Vec<Value> = items
        .into_iter()
        .map(|s| json!({"id": s["id"], "name": s["name"], "status": s["status"], "objective": crate::util::clip(s["objective"].as_str().unwrap_or(""), 160), "activity": s["activity"], "parent": s["parent"], "channels": s["channels"]}))
        .collect();
    ToolOut::json(json!({"total": total, "items": items}))
}

fn is_ancestor(c: &ToolCtx, ancestor: AgentId, mut id: AgentId) -> bool {
    if ancestor == ORCHESTRATOR {
        return true;
    }
    while let Some(p) = c.rt.registry.get(id).and_then(|a| a.parent) {
        if p == ancestor {
            return true;
        }
        id = p;
    }
    false
}

async fn agent_info(c: ToolCtx, a: Value) -> ToolOut {
    let id = a["id"].as_u64().unwrap_or(u64::MAX) as AgentId;
    let Some(t) = c.rt.registry.get(id) else {
        return ToolOut::err(format!("no agent {id}"));
    };
    let mut v = t.detail();
    let n = a["history"].as_u64().unwrap_or(0).min(30) as u32;
    if n > 0 && is_ancestor(&c, c.agent.id, id) {
        let rows = c
            .rt
            .store
            .read(move |db| json_rows(db, "SELECT data FROM (SELECT seq, data FROM messages WHERE agent = ?1 ORDER BY seq DESC LIMIT ?2) ORDER BY seq", rusqlite::params![id, n]))
            .await
            .unwrap_or_default();
        let items: Vec<Value> = rows
            .into_iter()
            .filter_map(|r| {
                let m: crate::model::Message = serde_json::from_value(r["msg"].clone()).ok()?;
                let mut it = hist_item(0, r["ts"].as_i64().unwrap_or(0), &m);
                it["text"] = json!(crate::util::clip(it["text"].as_str().unwrap_or(""), 800));
                Some(it)
            })
            .collect();
        v["recent_history"] = json!(items);
    }
    ToolOut::json(v)
}

async fn send_message(c: ToolCtx, a: Value) -> ToolOut {
    let to = a["to"].as_str().unwrap_or("").to_string();
    let to = if to.chars().all(|ch| ch.is_ascii_digit()) {
        format!("agent:{to}")
    } else {
        to
    };
    if to == "*" && c.agent.state.lock().perms & perm::BROADCAST == 0 {
        return ToolOut::err("broadcast is reserved for the orchestrator; use a #channel".into());
    }
    let kind = a["kind"]
        .as_str()
        .and_then(MailKind::parse)
        .unwrap_or(MailKind::Dm);
    let goal = c.agent.state.lock().goal_id;
    match c.rt.send(
        Some(c.agent.id),
        &to,
        kind,
        a["text"].as_str().unwrap_or("").to_string(),
        goal,
    ) {
        Ok(v) => ToolOut::json(v),
        Err(e) => ToolOut::err(e),
    }
}

fn chan(a: &Value) -> String {
    a["name"]
        .as_str()
        .unwrap_or("")
        .trim_start_matches('#')
        .to_lowercase()
}

async fn join_channel(c: ToolCtx, a: Value) -> ToolOut {
    let name = chan(&a);
    if name.is_empty() {
        return ToolOut::err("channel name required".into());
    }
    c.rt.channels.join(&name, c.agent.id, a["topic"].as_str());
    {
        let mut st = c.agent.state.lock();
        if !st.channels.contains(&name) {
            st.channels.push(name.clone());
        }
    }
    c.rt.persist(&c.agent);
    ToolOut::ok(format!("joined #{name}"))
}

async fn leave_channel(c: ToolCtx, a: Value) -> ToolOut {
    let name = chan(&a);
    c.rt.channels.leave(&name, c.agent.id);
    c.agent.state.lock().channels.retain(|x| *x != name);
    c.rt.persist(&c.agent);
    ToolOut::ok(format!("left #{name}"))
}

async fn report_progress(c: ToolCtx, a: Value) -> ToolOut {
    let p = a["progress"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
    let note = a["note"].as_str().unwrap_or("").to_string();
    let goal = c.agent.state.lock().goal_id;
    if let Some(g) = goal {
        c.rt.update_goal(g, |g| {
            g.progress = p;
            if g.status == crate::goals::GoalStatus::Pending {
                g.status = crate::goals::GoalStatus::Active;
            }
        });
    }
    c.rt.set_activity(&c.agent, crate::util::clip(&note, 120).to_string());
    if let Some(parent) = c.agent.parent {
        let _ = c.rt.send(
            Some(c.agent.id),
            &format!("agent:{parent}"),
            MailKind::Progress,
            format!("{:.0}% {note}", p * 100.0),
            goal,
        );
    }
    ToolOut::ok("progress recorded")
}

fn complete(a: Value) -> ToolOut {
    let v =
        json!({"summary": a["summary"], "result": a.get("result").cloned().unwrap_or(Value::Null)});
    ToolOut {
        text: "goal completed".into(),
        is_error: false,
        finish: Some(super::Finish::Complete(v)),
    }
}

fn target(c: &ToolCtx, a: &Value) -> Result<AgentId, String> {
    let id = a["id"].as_u64().ok_or("id required")? as AgentId;
    if id == ORCHESTRATOR || id == c.agent.id {
        return Err("cannot target the orchestrator or yourself".into());
    }
    if !is_ancestor(c, c.agent.id, id) {
        return Err(format!("agent {id} is not in your subtree"));
    }
    Ok(id)
}

async fn interrupt(c: ToolCtx, a: Value) -> ToolOut {
    match target(&c, &a) {
        Ok(id) => {
            c.rt.interrupt(id, a["note"].as_str().map(String::from));
            ToolOut::ok(format!("agent {id} interrupted"))
        }
        Err(e) => ToolOut::err(e),
    }
}

async fn terminate(c: ToolCtx, a: Value) -> ToolOut {
    match target(&c, &a) {
        Ok(id) => {
            c.rt.terminate(id, a["reason"].as_str().unwrap_or("terminated"));
            ToolOut::ok(format!("agent {id} terminated"))
        }
        Err(e) => ToolOut::err(e),
    }
}

async fn set_priority(c: ToolCtx, a: Value) -> ToolOut {
    let id = a["id"].as_u64().unwrap_or(u64::MAX) as AgentId;
    let p = a["priority"].as_u64().unwrap_or(100).min(255) as u8;
    let Some(t) = c.rt.registry.get(id) else {
        return ToolOut::err(format!("no agent {id}"));
    };
    let goal = {
        let mut st = t.state.lock();
        st.priority = p;
        st.goal_id
    };
    if let Some(g) = goal {
        c.rt.update_goal(g, |g| g.priority = p);
    }
    c.rt.persist(&t);
    c.rt.emit_agent(&t);
    ToolOut::ok(format!("agent {id} priority = {p}"))
}

async fn update_goal(c: ToolCtx, a: Value) -> ToolOut {
    let gid = a["goal_id"].as_u64().unwrap_or(0);
    let Some(g) = c.rt.goals.get(gid) else {
        return ToolOut::err(format!("no goal {gid}"));
    };
    let add: Vec<u64> = a["add_deps"]
        .as_array()
        .map(|x| x.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    if !add.is_empty()
        && let Err(e) = c.rt.goals.validate_deps(Some(gid), g.parent, &add)
    {
        return ToolOut::err(e);
    }
    let g = c.rt.update_goal(gid, |g| {
        if let Some(t) = a["title"].as_str() {
            g.title = t.into();
        }
        if let Some(t) = a["criteria"].as_str() {
            g.criteria = t.into();
        }
        if let Some(p) = a["priority"].as_u64() {
            g.priority = p.min(255) as u8;
        }
        if let Some(d) = a["deadline_s"].as_i64() {
            g.deadline = Some(crate::util::now_ms() + d * 1000);
        }
        g.deps.extend(&add);
    });
    if let Some(agent) = g
        .as_ref()
        .and_then(|g| g.agent_id)
        .and_then(|i| c.rt.registry.get(i))
    {
        {
            let mut st = agent.state.lock();
            if let Some(t) = a["criteria"].as_str() {
                st.criteria = t.into();
            }
            if let Some(p) = a["priority"].as_u64() {
                st.priority = p.min(255) as u8;
            }
        }
        c.rt.persist(&agent);
        let _ = c.rt.send(
            None,
            &format!("agent:{}", agent.id),
            MailKind::Steer,
            format!("Your goal {gid} was updated by the orchestrator: {a}"),
            Some(gid),
        );
    }
    ToolOut::json(serde_json::to_value(g).unwrap_or_default())
}

async fn wait(c: ToolCtx, a: Value) -> ToolOut {
    let secs = a["seconds"].as_u64().unwrap_or(60).clamp(1, 3600);
    ToolOut {
        text: format!("sleeping up to {secs}s. {}", c.rt.subtree_report(&c.agent)),
        is_error: false,
        finish: Some(super::Finish::Sleep(std::time::Duration::from_secs(secs))),
    }
}
