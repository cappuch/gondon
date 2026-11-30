// Virtual agent records and the live registry. An agent is data; it costs CPU only while a scheduler worker runs its turn.

use crate::irc::Mail;
use crate::model::{Message, Usage};
use dashmap::DashMap;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio_util::sync::CancellationToken;

pub type AgentId = u32;
pub const ORCHESTRATOR: AgentId = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Created, not yet scheduled.
    Idle,
    /// Waiting on goal dependencies.
    Blocked,
    /// In the run queue.
    Runnable,
    /// Turn in progress (context build, bookkeeping).
    Executing,
    AwaitingModel,
    AwaitingTool,
    /// Turn ended; sleeps until mail or child results arrive.
    Waiting,
    Completed,
    Failed,
    Cancelled,
}

impl Status {
    pub fn terminal(self) -> bool {
        matches!(self, Status::Completed | Status::Failed | Status::Cancelled)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Idle => "idle",
            Status::Blocked => "blocked",
            Status::Runnable => "runnable",
            Status::Executing => "executing",
            Status::AwaitingModel => "awaiting_model",
            Status::AwaitingTool => "awaiting_tool",
            Status::Waiting => "waiting",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Cancelled => "cancelled",
        }
    }
    pub const ALL: [Status; 10] = [
        Status::Idle,
        Status::Blocked,
        Status::Runnable,
        Status::Executing,
        Status::AwaitingModel,
        Status::AwaitingTool,
        Status::Waiting,
        Status::Completed,
        Status::Failed,
        Status::Cancelled,
    ];
}

/// Permission bits gating tool exposure.
pub mod perm {
    pub const BASIC: u16 = 1;
    pub const SPAWN: u16 = 2;
    pub const SHELL: u16 = 4;
    pub const FILE_READ: u16 = 8;
    pub const FILE_WRITE: u16 = 16;
    pub const NETWORK: u16 = 32;
    pub const SUPERVISE: u16 = 64;
    pub const BROADCAST: u16 = 128;
    pub const ALL: u16 = 0xff;

    pub fn parse(name: &str) -> u16 {
        match name {
            "spawn" => SPAWN,
            "shell" => SHELL,
            "file_read" => FILE_READ,
            "file_write" => FILE_WRITE,
            "network" => NETWORK,
            "supervise" => SUPERVISE,
            "broadcast" => BROADCAST,
            _ => 0,
        }
    }
}

/// Persisted, mutable agent state. Conversation lives in SQLite; `history` is a cache present only while active.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentState {
    pub name: String,
    pub objective: String,
    pub criteria: String,
    pub status: Status,
    pub activity: String,
    pub model: String,
    pub goal_id: Option<u64>,
    pub priority: u8,
    pub created_at: i64,
    pub last_active_at: i64,
    pub children: Vec<AgentId>,
    pub channels: Vec<String>,
    pub turns: u32,
    pub usage: Usage,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub perms: u16,
    /// Next conversation sequence number (= persisted message count).
    pub hist_len: u32,
    #[serde(skip)]
    pub history: Option<Vec<Message>>,
    #[serde(skip)]
    pub queued: bool,
    /// Bumped on each timed sleep; a timer fires only if its generation is still current.
    #[serde(skip)]
    pub sleep_gen: u64,
    /// Pending `wait()` deadline (unix ms). Persisted so a restart re-arms the timer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake_at: Option<i64>,
    /// Unread mail captured by a graceful restart; moved back into the mailbox on load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_mail: Vec<crate::irc::Mail>,
}

pub struct Agent {
    pub id: AgentId,
    pub parent: Option<AgentId>,
    pub depth: u8,
    /// Hierarchy root (orchestrator's direct child) used for fair scheduling.
    pub root: AgentId,
    pub state: Mutex<AgentState>,
    pub mailbox: Mutex<VecDeque<Arc<Mail>>>,
    pub cancel: Mutex<CancellationToken>,
}

impl Agent {
    pub fn role(&self) -> &'static str {
        if self.id == ORCHESTRATOR {
            "orchestrator"
        } else {
            "subagent"
        }
    }

    pub fn persist_json(&self) -> String {
        let st = self.state.lock();
        json!({"id": self.id, "parent": self.parent, "depth": self.depth, "root": self.root, "state": &*st}).to_string()
    }

    /// API summary shape (see web contract).
    pub fn summary(&self) -> Value {
        let st = self.state.lock();
        json!({
            "id": self.id, "parent": self.parent, "role": self.role(), "name": st.name, "objective": st.objective,
            "status": st.status.as_str(), "activity": st.activity, "model": st.model, "goal_id": st.goal_id,
            "depth": self.depth, "priority": st.priority, "created_at": st.created_at, "last_active_at": st.last_active_at,
            "children": st.children.len(), "channels": st.channels, "turns": st.turns, "usage": st.usage,
            "mailbox": self.mailbox.lock().len(),
        })
    }

    pub fn detail(&self) -> Value {
        let mut v = self.summary();
        let st = self.state.lock();
        v["criteria"] = json!(st.criteria);
        v["result"] = st.result.clone().unwrap_or(Value::Null);
        v["error"] = json!(st.error);
        v["children_ids"] = json!(st.children);
        v["permissions"] = json!(st.perms);
        v
    }
}

pub struct Registry {
    pub agents: DashMap<AgentId, Arc<Agent>>,
    next: AtomicU32,
}

impl Registry {
    pub fn new() -> Self {
        Self {
            agents: DashMap::new(),
            next: AtomicU32::new(1),
        }
    }

    pub fn next_id(&self) -> AgentId {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    pub fn bump_next(&self, seen: AgentId) {
        self.next.fetch_max(seen + 1, Ordering::Relaxed);
    }

    pub fn get(&self, id: AgentId) -> Option<Arc<Agent>> {
        self.agents.get(&id).map(|a| a.clone())
    }

    pub fn insert(&self, a: Arc<Agent>) {
        self.agents.insert(a.id, a);
    }

    pub fn len(&self) -> usize {
        self.agents.len()
    }

    pub fn counts(&self) -> [usize; 10] {
        let mut c = [0usize; 10];
        for a in self.agents.iter() {
            let s = a.state.lock().status;
            c[Status::ALL.iter().position(|x| *x == s).unwrap_or(0)] += 1;
        }
        c
    }

    /// Filtered listing sorted by id; returns (total matching, page).
    pub fn list(
        &self,
        status: Option<&str>,
        q: Option<&str>,
        parent: Option<AgentId>,
        offset: usize,
        limit: usize,
    ) -> (usize, Vec<Value>) {
        let q = q.map(str::to_lowercase).filter(|s| !s.is_empty());
        let mut hits: Vec<Arc<Agent>> = self
            .agents
            .iter()
            .filter(|a| parent.is_none_or(|p| a.parent == Some(p)))
            .filter(|a| {
                let st = a.state.lock();
                let active =
                    !st.status.terminal() && !matches!(st.status, Status::Waiting | Status::Idle);
                status.is_none_or(|s| s == st.status.as_str() || (s == "active" && active))
                    && q.as_deref().is_none_or(|q| {
                        st.name.to_lowercase().contains(q)
                            || st.objective.to_lowercase().contains(q)
                            || a.id.to_string() == q
                    })
            })
            .map(|a| a.clone())
            .collect();
        hits.sort_by_key(|a| a.id);
        let total = hits.len();
        (
            total,
            hits.into_iter()
                .skip(offset)
                .take(limit)
                .map(|a| a.summary())
                .collect(),
        )
    }
}
