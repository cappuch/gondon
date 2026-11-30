// SQLite persistence. One writer thread batches ops into transactions; a separate read connection serves queries.

use parking_lot::Mutex;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Duration;

pub enum Op {
    Agent {
        id: u32,
        data: String,
    },
    Goal {
        id: u64,
        data: String,
    },
    Msg {
        agent: u32,
        seq: u32,
        data: String,
    },
    ClearMsgs {
        agent: u32,
    },
    Mail {
        id: u64,
        sender: Option<u32>,
        to: String,
        kind: &'static str,
        goal: Option<u64>,
        ts: i64,
        status: &'static str,
        body: String,
    },
    Knowledge(Box<KnowledgeRow>),
    KnowledgeStatus {
        id: u64,
        status: &'static str,
        superseded_by: Option<u64>,
        note: Option<String>,
    },
    KnowledgeDelete {
        id: u64,
    },
    MemEvent {
        data: String,
    },
    ToolRun {
        id: u64,
        agent: u32,
        status: &'static str,
        data: String,
    },
    Chat {
        role: &'static str,
        text: String,
        ts: i64,
    },
    Flush(std::sync::mpsc::Sender<()>),
}

pub struct KnowledgeRow {
    pub id: u64,
    pub kind: String,
    pub title: String,
    pub content: String,
    pub tags: String,
    pub source_agent: Option<u32>,
    pub goal_id: Option<u64>,
    pub created_at: i64,
    pub status: &'static str,
    pub confidence: Option<f32>,
    pub supersedes: Option<u64>,
    pub hash: i64,
    pub embedding: Vec<u8>,
}

pub struct Store {
    tx: SyncSender<Op>,
    read: Arc<Mutex<Connection>>,
    pub writes: Arc<AtomicU64>,
}

const SCHEMA: &str = r#"
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
CREATE TABLE IF NOT EXISTS agents(id INTEGER PRIMARY KEY, data TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS goals(id INTEGER PRIMARY KEY, data TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS messages(agent INTEGER, seq INTEGER, data TEXT NOT NULL, PRIMARY KEY(agent, seq)) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS mail(id INTEGER PRIMARY KEY, sender INTEGER, recipient TEXT, kind TEXT, goal INTEGER, ts INTEGER, status TEXT, body TEXT);
CREATE INDEX IF NOT EXISTS mail_recipient ON mail(recipient, id);
CREATE INDEX IF NOT EXISTS mail_sender ON mail(sender, id);
CREATE TABLE IF NOT EXISTS knowledge(id INTEGER PRIMARY KEY, kind TEXT, title TEXT, content TEXT, tags TEXT,
  source_agent INTEGER, goal_id INTEGER, created_at INTEGER, status TEXT, confidence REAL, supersedes INTEGER,
  superseded_by INTEGER, notes TEXT NOT NULL DEFAULT '', hash INTEGER, embedding BLOB);
CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_fts USING fts5(title, content, tags, content='knowledge', content_rowid='id');
CREATE TABLE IF NOT EXISTS mem_events(id INTEGER PRIMARY KEY AUTOINCREMENT, data TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS tool_runs(id INTEGER PRIMARY KEY, agent INTEGER, status TEXT, data TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS tool_runs_agent ON tool_runs(agent, id);
CREATE TABLE IF NOT EXISTS chat(id INTEGER PRIMARY KEY AUTOINCREMENT, role TEXT, text TEXT, ts INTEGER);
"#;

impl Store {
    pub fn open(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("gondon.db");
        let w = Connection::open(&path)?;
        w.execute_batch(SCHEMA)?;
        let r = Connection::open(&path)?;
        r.busy_timeout(Duration::from_secs(5))?;
        // Bounded queue: producers block briefly when the writer falls behind (backpressure instead of unbounded RAM).
        let (tx, rx) = sync_channel(65_536);
        let writes = Arc::new(AtomicU64::new(0));
        let wc = writes.clone();
        std::thread::Builder::new()
            .name("gondon-db-writer".into())
            .spawn(move || writer(w, rx, wc))?;
        Ok(Self {
            tx,
            read: Arc::new(Mutex::new(r)),
            writes,
        })
    }

    pub fn put(&self, op: Op) {
        if self.tx.send(op).is_err() {
            tracing::error!("db writer gone");
        }
    }

    /// Blocks until every op queued before this call is committed.
    pub fn flush(&self) {
        let (tx, rx) = std::sync::mpsc::channel();
        self.put(Op::Flush(tx));
        let _ = rx.recv();
    }

    /// Runs a read query on the blocking pool after every write queued before the call has committed
    /// (read-your-writes: callers publish/append and then immediately query).
    pub async fn read<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    ) -> anyhow::Result<T> {
        let (c, tx) = (self.read.clone(), self.tx.clone());
        Ok(tokio::task::spawn_blocking(move || {
            let (ack, done) = std::sync::mpsc::channel();
            if tx.send(Op::Flush(ack)).is_ok() {
                let _ = done.recv();
            }
            f(&c.lock())
        })
        .await??)
    }

    /// Synchronous read, for startup and blocking contexts.
    pub fn read_sync<T>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> anyhow::Result<T> {
        Ok(f(&self.read.lock())?)
    }
}

fn writer(mut c: Connection, rx: Receiver<Op>, writes: Arc<AtomicU64>) {
    let mut acks = Vec::new();
    while let Ok(first) = rx.recv() {
        let tx = match c.transaction() {
            Ok(t) => t,
            Err(e) => {
                tracing::error!("db begin: {e}");
                continue;
            }
        };
        let mut n = 0u64;
        let mut next = Some(first);
        while let Some(op) = next.take() {
            if let Op::Flush(a) = op {
                acks.push(a);
            } else if let Err(e) = apply(&tx, op) {
                tracing::error!("db write: {e}");
            }
            n += 1;
            if n < 2048 {
                next = rx.try_recv().ok();
            }
        }
        if let Err(e) = tx.commit() {
            tracing::error!("db commit: {e}");
        }
        writes.fetch_add(n, Ordering::Relaxed);
        for a in acks.drain(..) {
            let _ = a.send(());
        }
    }
}

fn apply(c: &Connection, op: Op) -> rusqlite::Result<()> {
    match op {
        Op::Agent { id, data } => {
            c.prepare_cached("INSERT OR REPLACE INTO agents(id, data) VALUES(?1, ?2)")?
                .execute(params![id, data])?;
        }
        Op::Goal { id, data } => {
            c.prepare_cached("INSERT OR REPLACE INTO goals(id, data) VALUES(?1, ?2)")?
                .execute(params![id as i64, data])?;
        }
        Op::Msg { agent, seq, data } => {
            c.prepare_cached(
                "INSERT OR REPLACE INTO messages(agent, seq, data) VALUES(?1, ?2, ?3)",
            )?
            .execute(params![agent, seq, data])?;
        }
        Op::ClearMsgs { agent } => {
            c.prepare_cached("DELETE FROM messages WHERE agent = ?1")?
                .execute(params![agent])?;
        }
        Op::Mail {
            id,
            sender,
            to,
            kind,
            goal,
            ts,
            status,
            body,
        } => {
            c.prepare_cached("INSERT OR REPLACE INTO mail(id, sender, recipient, kind, goal, ts, status, body) VALUES(?1,?2,?3,?4,?5,?6,?7,?8)")?
                .execute(params![id as i64, sender, to, kind, goal.map(|g| g as i64), ts, status, body])?;
        }
        Op::Knowledge(k) => {
            c.prepare_cached(
                "INSERT INTO knowledge(id, kind, title, content, tags, source_agent, goal_id, created_at, status, confidence, supersedes, hash, embedding)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            )?
            .execute(params![
                k.id as i64, k.kind, k.title, k.content, k.tags, k.source_agent, k.goal_id.map(|g| g as i64), k.created_at,
                k.status, k.confidence, k.supersedes.map(|g| g as i64), k.hash, k.embedding
            ])?;
            c.prepare_cached(
                "INSERT INTO knowledge_fts(rowid, title, content, tags) VALUES(?1, ?2, ?3, ?4)",
            )?
            .execute(params![k.id as i64, k.title, k.content, k.tags])?;
        }
        Op::KnowledgeStatus {
            id,
            status,
            superseded_by,
            note,
        } => {
            c.prepare_cached(
                "UPDATE knowledge SET status = ?2, superseded_by = COALESCE(?3, superseded_by),
                 notes = CASE WHEN ?4 IS NULL THEN notes ELSE notes || ?4 || char(10) END WHERE id = ?1",
            )?
            .execute(params![id as i64, status, superseded_by.map(|g| g as i64), note])?;
        }
        Op::KnowledgeDelete { id } => {
            let row: Option<(String, String, String)> = c
                .query_row(
                    "SELECT title, content, tags FROM knowledge WHERE id = ?1",
                    [id as i64],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            if let Some((t, b, g)) = row {
                c.execute("INSERT INTO knowledge_fts(knowledge_fts, rowid, title, content, tags) VALUES('delete', ?1, ?2, ?3, ?4)", params![id as i64, t, b, g])?;
                c.execute("DELETE FROM knowledge WHERE id = ?1", [id as i64])?;
            }
        }
        Op::MemEvent { data } => {
            c.prepare_cached("INSERT INTO mem_events(data) VALUES(?1)")?
                .execute([data])?;
        }
        Op::ToolRun {
            id,
            agent,
            status,
            data,
        } => {
            c.prepare_cached(
                "INSERT OR REPLACE INTO tool_runs(id, agent, status, data) VALUES(?1,?2,?3,?4)",
            )?
            .execute(params![id as i64, agent, status, data])?;
        }
        Op::Chat { role, text, ts } => {
            c.prepare_cached("INSERT INTO chat(role, text, ts) VALUES(?1,?2,?3)")?
                .execute(params![role, text, ts])?;
        }
        Op::Flush(_) => {}
    }
    Ok(())
}

/// Collects JSON rows from a single-column query.
pub fn json_rows(
    c: &Connection,
    sql: &str,
    p: impl rusqlite::Params,
) -> rusqlite::Result<Vec<Value>> {
    let mut st = c.prepare_cached(sql)?;
    let rows = st.query_map(p, |r| r.get::<_, String>(0))?;
    Ok(rows
        .filter_map(|r| r.ok())
        .filter_map(|s| serde_json::from_str(&s).ok())
        .collect())
}
