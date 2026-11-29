// Live event bus feeding WebSocket clients, plus a bounded ring of recent events for late joiners.

use crate::util::now_ms;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::broadcast;

#[derive(Debug, Serialize)]
pub struct Event {
    pub seq: u64,
    pub ts: i64,
    pub kind: &'static str,
    pub agent_id: Option<u32>,
    pub data: Value,
}

pub struct EventBus {
    tx: broadcast::Sender<Arc<Event>>,
    seq: AtomicU64,
    recent: Mutex<VecDeque<Arc<Event>>>,
    pub published: AtomicU64,
}

const RECENT: usize = 500;

impl EventBus {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(8192);
        Self {
            tx,
            seq: AtomicU64::new(0),
            recent: Mutex::new(VecDeque::with_capacity(RECENT)),
            published: AtomicU64::new(0),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Event>> {
        self.tx.subscribe()
    }

    /// Publishes an event. High-rate kinds (delta, stats) skip the recent ring.
    pub fn emit(&self, kind: &'static str, agent_id: Option<u32>, data: Value) {
        let ev = Arc::new(Event {
            seq: self.seq.fetch_add(1, Ordering::Relaxed),
            ts: now_ms(),
            kind,
            agent_id,
            data,
        });
        self.published.fetch_add(1, Ordering::Relaxed);
        if !matches!(kind, "delta" | "stats" | "agent") {
            let mut r = self.recent.lock();
            if r.len() == RECENT {
                r.pop_front();
            }
            r.push_back(ev.clone());
        }
        // No receivers is fine: nobody is watching.
        let _ = self.tx.send(ev);
    }

    pub fn recent(&self, limit: usize) -> Vec<Arc<Event>> {
        self.recent
            .lock()
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }
}
