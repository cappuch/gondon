// IRC-inspired messaging primitives: mail records, kinds, and channels with membership.

use crate::agent::AgentId;
use dashmap::DashMap;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MailKind {
    Dm,
    Channel,
    Broadcast,
    Help,
    Handoff,
    Status,
    Progress,
    Announce,
    Result,
    Steer,
}

impl MailKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MailKind::Dm => "dm",
            MailKind::Channel => "channel",
            MailKind::Broadcast => "broadcast",
            MailKind::Help => "help",
            MailKind::Handoff => "handoff",
            MailKind::Status => "status",
            MailKind::Progress => "progress",
            MailKind::Announce => "announce",
            MailKind::Result => "result",
            MailKind::Steer => "steer",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "dm" => MailKind::Dm,
            "help" => MailKind::Help,
            "handoff" => MailKind::Handoff,
            "status" => MailKind::Status,
            "progress" => MailKind::Progress,
            "announce" => MailKind::Announce,
            _ => return None,
        })
    }

    /// Whether arrival wakes a sleeping recipient. Progress never does; results are gated by the runtime.
    pub fn wakes(self) -> bool {
        !matches!(self, MailKind::Progress)
    }
}

#[derive(Debug, Clone)]
pub struct Mail {
    pub id: u64,
    pub from: Option<AgentId>,
    /// "agent:N", "#chan", "*", "user"
    pub to: String,
    pub kind: MailKind,
    pub body: String,
    pub ts: i64,
    pub goal_id: Option<u64>,
}

impl Mail {
    pub fn json(&self, status: &str) -> Value {
        json!({"id": self.id, "from": self.from, "to": self.to, "kind": self.kind.as_str(), "body": self.body,
               "ts": self.ts, "status": status, "goal_id": self.goal_id})
    }

    /// How the mail appears in the recipient's context.
    pub fn render(&self, sender_name: &str) -> String {
        let from = match self.from {
            None => "user".to_string(),
            Some(id) => format!("agent {id} ({sender_name})"),
        };
        let via = if self.to.starts_with('#') || self.to == "*" {
            format!(" via {}", self.to)
        } else {
            String::new()
        };
        format!(
            "[mail #{} {} from {from}{via}] {}",
            self.id,
            self.kind.as_str(),
            self.body
        )
    }
}

pub struct Channel {
    pub topic: String,
    pub members: BTreeSet<AgentId>,
    pub messages: u64,
}

pub struct Channels {
    pub map: DashMap<String, Channel>,
    next_mail: AtomicU64,
}

impl Channels {
    pub fn new() -> Self {
        Self {
            map: DashMap::new(),
            next_mail: AtomicU64::new(1),
        }
    }

    pub fn next_mail_id(&self) -> u64 {
        self.next_mail.fetch_add(1, Ordering::Relaxed)
    }

    pub fn bump_mail(&self, seen: u64) {
        self.next_mail.fetch_max(seen + 1, Ordering::Relaxed);
    }

    pub fn join(&self, name: &str, who: AgentId, topic: Option<&str>) {
        let mut c = self.map.entry(name.to_string()).or_insert_with(|| Channel {
            topic: String::new(),
            members: BTreeSet::new(),
            messages: 0,
        });
        c.members.insert(who);
        if let Some(t) = topic.filter(|t| !t.is_empty()) {
            c.topic = t.to_string();
        }
    }

    pub fn leave(&self, name: &str, who: AgentId) {
        if let Some(mut c) = self.map.get_mut(name) {
            c.members.remove(&who);
        }
    }

    /// Members to fan out to (sender excluded), counting the message.
    pub fn fanout(&self, name: &str, from: Option<AgentId>) -> Option<Vec<AgentId>> {
        let mut c = self.map.get_mut(name)?;
        c.messages += 1;
        Some(
            c.members
                .iter()
                .copied()
                .filter(|m| Some(*m) != from)
                .collect(),
        )
    }

    pub fn list(&self) -> Vec<Value> {
        let mut v: Vec<Value> = self
            .map
            .iter()
            .map(|c| json!({"name": c.key(), "topic": c.topic, "members": c.members, "messages": c.messages}))
            .collect();
        v.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        v
    }
}
