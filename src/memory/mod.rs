// Shared knowledge pool: provenance-tracked entries, batched local embeddings, flat vector index + FTS5 hybrid search.

pub mod embed;

use crate::events::EventBus;
use crate::store::{KnowledgeRow, Op, Store};
use crate::util::now_ms;
use embed::Embedder;
use parking_lot::RwLock;
use rusqlite::params_from_iter;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot};

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Unverified,
    Verified,
    Disputed,
    Superseded,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Unverified => "unverified",
            Status::Verified => "verified",
            Status::Disputed => "disputed",
            Status::Superseded => "superseded",
        }
    }
    fn parse(s: &str) -> Self {
        match s {
            "verified" => Status::Verified,
            "disputed" => Status::Disputed,
            "superseded" => Status::Superseded,
            _ => Status::Unverified,
        }
    }
}

struct Meta {
    id: u64,
    kind: Box<str>,
    tags: Box<str>,
    source: Option<u32>,
    status: Status,
    hash: u64,
    created_at: i64,
}

/// Flat, contiguous vector index. Brute-force dot product over normalised vectors: exact, cache-friendly,
/// and ~1-5 ms per query at 100k x 384 dims, which beats HNSW build/memory cost at Gondon's scale.
struct Index {
    dim: usize,
    vecs: Vec<f32>,
    meta: Vec<Meta>,
    pos: HashMap<u64, usize>,
    hashes: HashMap<u64, u64>,
}

impl Index {
    fn push(&mut self, m: Meta, v: &[f32]) {
        self.pos.insert(m.id, self.meta.len());
        self.hashes.insert(m.hash, m.id);
        self.vecs.extend_from_slice(v);
        self.meta.push(m);
    }

    fn remove(&mut self, id: u64) {
        let Some(i) = self.pos.remove(&id) else {
            return;
        };
        let last = self.meta.len() - 1;
        self.hashes.remove(&self.meta[i].hash);
        self.meta.swap_remove(i);
        if i != last {
            let (d, s) = (self.dim, last * self.dim);
            self.vecs.copy_within(s..s + d, i * d);
            self.pos.insert(self.meta[i].id, i);
        }
        self.vecs.truncate(last * self.dim);
    }

    fn vec(&self, i: usize) -> &[f32] {
        &self.vecs[i * self.dim..(i + 1) * self.dim]
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct Query {
    #[serde(default, alias = "q")]
    pub query: String,
    pub kind: Option<String>,
    pub tag: Option<String>,
    pub agent: Option<u32>,
    #[serde(default)]
    pub include_superseded: bool,
    pub limit: Option<usize>,
}

pub struct Publish {
    pub kind: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    pub source: Option<u32>,
    pub goal: Option<u64>,
    pub confidence: Option<f32>,
    pub supersedes: Option<u64>,
}

pub struct Published {
    pub id: u64,
    pub duplicate_of: Option<u64>,
}

type EmbedJob = (String, oneshot::Sender<Vec<f32>>);

pub struct Memory {
    index: RwLock<Index>,
    embed_tx: mpsc::Sender<EmbedJob>,
    embedder: Arc<dyn Embedder>,
    store: Arc<Store>,
    events: Arc<EventBus>,
    next_id: AtomicU64,
    dedup: f32,
    pub searches: AtomicU64,
}

const KCOLS: &str = "id, kind, title, content, tags, source_agent, goal_id, created_at, status, confidence, supersedes, superseded_by, notes";

fn row_json(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let tags: String = r.get(4)?;
    Ok(json!({
        "id": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?, "title": r.get::<_, String>(2)?,
        "content": r.get::<_, String>(3)?,
        "tags": tags.split(',').filter(|t| !t.is_empty()).collect::<Vec<_>>(),
        "source_agent": r.get::<_, Option<u32>>(5)?, "goal_id": r.get::<_, Option<i64>>(6)?,
        "created_at": r.get::<_, i64>(7)?, "status": r.get::<_, String>(8)?, "confidence": r.get::<_, Option<f64>>(9)?,
        "supersedes": r.get::<_, Option<i64>>(10)?, "superseded_by": r.get::<_, Option<i64>>(11)?,
        "notes": r.get::<_, String>(12)?,
    }))
}

fn content_hash(s: &str) -> u64 {
    let norm: String = s
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let mut h = 0xcbf29ce484222325u64;
    for b in norm.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

impl Memory {
    /// Loads the index from SQLite, re-embedding only entries whose stored vector does not match the embedder.
    pub fn open(
        embedder: Box<dyn Embedder>,
        store: Arc<Store>,
        events: Arc<EventBus>,
        dedup: f32,
    ) -> anyhow::Result<Arc<Self>> {
        let embedder: Arc<dyn Embedder> = Arc::from(embedder);
        let dim = embedder.dim();
        let rows = store.read_sync(|c| {
            let mut st = c.prepare("SELECT id, kind, tags, source_agent, status, hash, embedding, created_at, title, content FROM knowledge ORDER BY id")?;
            let rows = st.query_map([], |r| {
                Ok((
                    Meta {
                        id: r.get::<_, i64>(0)? as u64,
                        kind: r.get::<_, String>(1)?.into(),
                        tags: r.get::<_, String>(2)?.into(),
                        source: r.get(3)?,
                        status: Status::parse(&r.get::<_, String>(4)?),
                        hash: r.get::<_, i64>(5)? as u64,
                        created_at: r.get(7)?,
                    },
                    r.get::<_, Vec<u8>>(6)?,
                    format!("{}\n{}", r.get::<_, String>(8)?, r.get::<_, String>(9)?),
                ))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        let mut idx = Index {
            dim,
            vecs: Vec::with_capacity(rows.len() * dim),
            meta: Vec::new(),
            pos: HashMap::new(),
            hashes: HashMap::new(),
        };
        let mut max_id = 0;
        let mut stale = 0;
        for (m, blob, text) in rows {
            max_id = max_id.max(m.id);
            let v: Vec<f32> = if blob.len() == dim * 4 {
                blob.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect()
            } else {
                stale += 1;
                embedder.embed(&[&text]).remove(0)
            };
            idx.push(m, &v);
        }
        if stale > 0 {
            tracing::info!(stale, "re-embedded knowledge entries for new embedder");
        }
        let (embed_tx, rx) = mpsc::channel(4096);
        let mem = Arc::new(Self {
            index: RwLock::new(idx),
            embed_tx,
            embedder: embedder.clone(),
            store,
            events,
            next_id: AtomicU64::new(max_id + 1),
            dedup,
            searches: AtomicU64::new(0),
        });
        tokio::spawn(batcher(embedder, rx));
        Ok(mem)
    }

    pub fn len(&self) -> usize {
        self.index.read().meta.len()
    }

    pub fn embedder_name(&self) -> &str {
        self.embedder.name()
    }

    async fn embed(&self, text: String) -> Vec<f32> {
        let (tx, rx) = oneshot::channel();
        if self.embed_tx.send((text, tx)).await.is_err() {
            return vec![0.0; self.embedder.dim()];
        }
        rx.await.unwrap_or_else(|_| vec![0.0; self.embedder.dim()])
    }

    fn event(
        &self,
        kind: &str,
        agent: Option<u32>,
        query: Option<&str>,
        entry: Option<u64>,
        hits: Option<usize>,
    ) {
        let data = json!({"ts": now_ms(), "kind": kind, "agent_id": agent, "query": query, "entry_id": entry, "hits": hits});
        self.store.put(Op::MemEvent {
            data: data.to_string(),
        });
        self.events.emit("memory", agent, data);
    }

    pub async fn publish(&self, p: Publish) -> Published {
        let hash = content_hash(&p.content);
        if let Some(&id) = self.index.read().hashes.get(&hash) {
            return Published {
                id,
                duplicate_of: Some(id),
            };
        }
        let text = format!("{}\n{}", p.title, crate::util::clip(&p.content, 8000));
        let v = self.embed(text).await;
        let mut idx = self.index.write();
        if let Some(&id) = idx.hashes.get(&hash) {
            return Published {
                id,
                duplicate_of: Some(id),
            };
        }
        let near = (0..idx.meta.len())
            .filter(|&i| {
                *idx.meta[i].kind == *p.kind
                    && idx.meta[i].status != Status::Superseded
                    && Some(idx.meta[i].id) != p.supersedes
            })
            .map(|i| (dot(idx.vec(i), &v), idx.meta[i].id))
            .max_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((s, id)) = near.filter(|(s, _)| *s >= self.dedup) {
            tracing::debug!(score = s, id, "near-duplicate knowledge rejected");
            return Published {
                id,
                duplicate_of: Some(id),
            };
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let tags = p
            .tags
            .iter()
            .map(|t| t.trim().to_lowercase().replace(',', " "))
            .collect::<Vec<_>>()
            .join(",");
        let created_at = now_ms();
        idx.push(
            Meta {
                id,
                kind: p.kind.clone().into(),
                tags: tags.clone().into(),
                source: p.source,
                status: Status::Unverified,
                hash,
                created_at,
            },
            &v,
        );
        if let Some(old) = p.supersedes
            && let Some(&i) = idx.pos.get(&old)
        {
            idx.meta[i].status = Status::Superseded;
            self.store.put(Op::KnowledgeStatus {
                id: old,
                status: "superseded",
                superseded_by: Some(id),
                note: None,
            });
        }
        drop(idx);
        self.store.put(Op::Knowledge(Box::new(KnowledgeRow {
            id,
            kind: p.kind,
            title: p.title,
            content: p.content,
            tags,
            source_agent: p.source,
            goal_id: p.goal,
            created_at,
            status: "unverified",
            confidence: p.confidence,
            supersedes: p.supersedes,
            hash: hash as i64,
            embedding: v.iter().flat_map(|f| f.to_le_bytes()).collect(),
        })));
        self.event("publish", p.source, None, Some(id), None);
        Published {
            id,
            duplicate_of: None,
        }
    }

    fn matches(m: &Meta, q: &Query) -> bool {
        (q.include_superseded || m.status != Status::Superseded)
            && q.kind.as_deref().is_none_or(|k| *m.kind == *k)
            && q.agent.is_none_or(|a| m.source == Some(a))
            && q.tag
                .as_deref()
                .is_none_or(|t| m.tags.split(',').any(|x| x == t.to_lowercase()))
    }

    /// Hybrid search: cosine over the flat index fused with FTS5 bm25 rank. Empty query = most recent matching.
    pub async fn search(&self, q: Query, by: Option<u32>) -> anyhow::Result<Vec<Value>> {
        self.searches.fetch_add(1, Ordering::Relaxed);
        let limit = q.limit.unwrap_or(8).clamp(1, 100);
        let mut scores: HashMap<u64, f32> = HashMap::new();
        if q.query.trim().is_empty() {
            let idx = self.index.read();
            let mut recent: Vec<&Meta> = idx.meta.iter().filter(|m| Self::matches(m, &q)).collect();
            recent.sort_by_key(|m| std::cmp::Reverse(m.created_at));
            for m in recent.into_iter().take(limit) {
                scores.insert(m.id, 0.0);
            }
        } else {
            let v = self.embed(q.query.clone()).await;
            let fts = fts_query(&q.query);
            let kw: Vec<u64> = if fts.is_empty() {
                vec![]
            } else {
                let n = limit * 4;
                self.store
                    .read(move |c| {
                        let mut st = c.prepare_cached("SELECT rowid FROM knowledge_fts WHERE knowledge_fts MATCH ?1 ORDER BY rank LIMIT ?2")?;
                        let r = st.query_map(rusqlite::params![fts, n as i64], |r| r.get::<_, i64>(0))?;
                        Ok(r.filter_map(|x| x.ok()).map(|x| x as u64).collect())
                    })
                    .await
                    .unwrap_or_default()
            };
            let idx = self.index.read();
            let mut sims: Vec<(f32, u64)> = idx
                .meta
                .iter()
                .enumerate()
                .filter(|(_, m)| Self::matches(m, &q))
                .map(|(i, m)| (dot(idx.vec(i), &v), m.id))
                .collect();
            let k = (limit * 4).min(sims.len());
            if k > 0 {
                sims.select_nth_unstable_by(k - 1, |a, b| b.0.total_cmp(&a.0));
            }
            for &(s, id) in &sims[..k] {
                scores.insert(id, 0.65 * s.max(0.0));
            }
            for (rank, id) in kw.into_iter().enumerate() {
                if idx
                    .pos
                    .get(&id)
                    .is_some_and(|&i| Self::matches(&idx.meta[i], &q))
                {
                    *scores.entry(id).or_insert(0.0) += 0.35 / (1.0 + rank as f32 * 0.25);
                }
            }
        }
        let mut ranked: Vec<(u64, f32)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(b.0.cmp(&a.0)));
        ranked.truncate(limit);
        let ids: Vec<i64> = ranked.iter().map(|r| r.0 as i64).collect();
        let mut rows = self.load(ids).await?;
        for r in rows.iter_mut() {
            let id = r["id"].as_u64().unwrap_or(0);
            if let Some((_, s)) = ranked.iter().find(|x| x.0 == id) {
                r["score"] = json!((*s * 1000.0).round() / 1000.0);
            }
        }
        rows.sort_by(|a, b| {
            b["score"]
                .as_f64()
                .partial_cmp(&a["score"].as_f64())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        if by.is_some() || !q.query.is_empty() {
            self.event("search", by, Some(&q.query), None, Some(rows.len()));
        }
        Ok(rows)
    }

    async fn load(&self, ids: Vec<i64>) -> anyhow::Result<Vec<Value>> {
        if ids.is_empty() {
            return Ok(vec![]);
        }
        self.store
            .read(move |c| {
                let ph = vec!["?"; ids.len()].join(",");
                let mut st =
                    c.prepare(&format!("SELECT {KCOLS} FROM knowledge WHERE id IN ({ph})"))?;
                let r = st.query_map(params_from_iter(ids.iter()), row_json)?;
                r.collect()
            })
            .await
    }

    pub async fn get(&self, id: u64, by: Option<u32>) -> Option<Value> {
        let r = self.load(vec![id as i64]).await.ok()?.pop();
        if r.is_some() {
            self.event("retrieve", by, None, Some(id), None);
        }
        r
    }

    /// Verify or dispute an entry. Corrections go through `publish` with `supersedes`.
    pub fn review(&self, id: u64, verify: bool, note: &str, by: Option<u32>) -> bool {
        let status = if verify {
            Status::Verified
        } else {
            Status::Disputed
        };
        {
            let mut idx = self.index.write();
            let Some(&i) = idx.pos.get(&id) else {
                return false;
            };
            idx.meta[i].status = status;
        }
        let who = by.map_or("user".to_string(), |a| format!("agent {a}"));
        self.store.put(Op::KnowledgeStatus {
            id,
            status: status.as_str(),
            superseded_by: None,
            note: Some(format!("[{} by {who}] {note}", status.as_str())),
        });
        self.event(
            if verify { "verify" } else { "challenge" },
            by,
            Some(note),
            Some(id),
            None,
        );
        true
    }

    /// Drops unverified entries older than `days`, and the oldest unverified entries beyond `max`.
    pub fn retain(&self, days: u32, max: usize) -> usize {
        let cutoff = if days == 0 {
            i64::MIN
        } else {
            now_ms() - days as i64 * 86_400_000
        };
        let mut idx = self.index.write();
        let mut drop: Vec<u64> = idx
            .meta
            .iter()
            .filter(|m| m.status != Status::Verified && m.created_at < cutoff)
            .map(|m| m.id)
            .collect();
        let over = idx
            .meta
            .len()
            .saturating_sub(drop.len())
            .saturating_sub(max);
        if over > 0 {
            let mut old: Vec<&Meta> = idx
                .meta
                .iter()
                .filter(|m| m.status != Status::Verified && m.created_at >= cutoff)
                .collect();
            old.sort_by_key(|m| m.created_at);
            drop.extend(old.into_iter().take(over).map(|m| m.id));
        }
        for &id in &drop {
            idx.remove(id);
            self.store.put(Op::KnowledgeDelete { id });
        }
        drop.len()
    }
}

/// FTS5 query from free text: quoted alphanumeric terms OR'ed, so user input can never inject FTS syntax.
fn fts_query(q: &str) -> String {
    q.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() > 1)
        .take(16)
        .map(|w| format!("\"{}\"", w.to_lowercase()))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Groups concurrent embedding requests into batches run on the blocking pool. No artificial delay: requests that
/// arrive while a batch is embedding queue up and form the next batch.
async fn batcher(e: Arc<dyn Embedder>, mut rx: mpsc::Receiver<EmbedJob>) {
    while let Some(first) = rx.recv().await {
        let mut jobs = vec![first];
        while jobs.len() < 64 {
            match rx.try_recv() {
                Ok(j) => jobs.push(j),
                Err(_) => break,
            }
        }
        let e = e.clone();
        let res = tokio::task::spawn_blocking(move || {
            let texts: Vec<&str> = jobs.iter().map(|j| j.0.as_str()).collect();
            let vs = e.embed(&texts);
            (jobs, vs)
        })
        .await;
        if let Ok((jobs, vs)) = res {
            for ((_, tx), v) in jobs.into_iter().zip(vs) {
                let _ = tx.send(v);
            }
        }
    }
}
