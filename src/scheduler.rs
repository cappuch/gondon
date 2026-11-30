// Run queue + bounded dispatcher. Each dequeue runs one agent turn; fairness across hierarchies via stride scheduling.

use crate::agent::AgentId;
use parking_lot::Mutex;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;
use tokio::sync::{Notify, Semaphore};

const STRIDE: u64 = 1 << 20;

struct RootQ {
    /// (priority, FIFO tiebreak, agent, enqueue time)
    heap: BinaryHeap<(u8, Reverse<u64>, AgentId, Reverse<Instant>)>,
    pass: u64,
}

#[derive(Default)]
struct RunQueue {
    roots: HashMap<AgentId, RootQ>,
    seq: u64,
    len: usize,
}

impl RunQueue {
    fn push(&mut self, root: AgentId, id: AgentId, prio: u8) {
        self.seq += 1;
        // A root re-entering the queue starts at the current minimum pass, so a long-idle hierarchy cannot monopolise.
        let min_pass = self
            .roots
            .values()
            .filter(|r| !r.heap.is_empty())
            .map(|r| r.pass)
            .min()
            .unwrap_or(0);
        let q = self.roots.entry(root).or_insert_with(|| RootQ {
            heap: BinaryHeap::new(),
            pass: min_pass,
        });
        if q.heap.is_empty() {
            q.pass = q.pass.max(min_pass);
        }
        q.heap
            .push((prio, Reverse(self.seq), id, Reverse(Instant::now())));
        self.len += 1;
    }

    /// Picks the hierarchy with the lowest pass, then its highest-priority agent. Pass advances inversely to priority.
    fn pop(&mut self) -> Option<(AgentId, Instant)> {
        let root = *self
            .roots
            .iter()
            .filter(|(_, q)| !q.heap.is_empty())
            .min_by_key(|(r, q)| (q.pass, **r))?
            .0;
        let q = self.roots.get_mut(&root)?;
        let (prio, _, id, Reverse(t)) = q.heap.pop()?;
        q.pass += STRIDE / (prio as u64 + 1);
        self.len -= 1;
        if q.heap.is_empty() && self.roots.len() > 64 {
            self.roots.remove(&root);
        }
        Some((id, t))
    }
}

/// Log2 histogram of microsecond latencies.
pub struct Histogram {
    buckets: [AtomicU64; 40],
    count: AtomicU64,
    sum_us: AtomicU64,
}

impl Default for Histogram {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            count: AtomicU64::new(0),
            sum_us: AtomicU64::new(0),
        }
    }
}

impl Histogram {
    pub fn record(&self, us: u64) {
        let b = (64 - us.max(1).leading_zeros()) as usize;
        self.buckets[b.min(39)].fetch_add(1, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_us.fetch_add(us, Ordering::Relaxed);
    }

    /// Upper bound (µs) of the bucket holding quantile `q`.
    pub fn quantile(&self, q: f64) -> u64 {
        let n = self.count.load(Ordering::Relaxed);
        if n == 0 {
            return 0;
        }
        let target = (n as f64 * q).ceil() as u64;
        let mut acc = 0;
        for (i, b) in self.buckets.iter().enumerate() {
            acc += b.load(Ordering::Relaxed);
            if acc >= target {
                return 1u64 << i;
            }
        }
        u64::MAX
    }

    pub fn reset(&self) {
        self.buckets
            .iter()
            .for_each(|b| b.store(0, Ordering::Relaxed));
        self.count.store(0, Ordering::Relaxed);
        self.sum_us.store(0, Ordering::Relaxed);
    }
}

pub struct Scheduler {
    queue: Mutex<RunQueue>,
    notify: Notify,
    permits: Arc<Semaphore>,
    max_active: AtomicUsize,
    pub executing: AtomicUsize,
    /// While set, queued agents stay queued (graceful restart drains running turns first).
    paused: std::sync::atomic::AtomicBool,
    resumed: Notify,
    pub turns: AtomicU64,
    pub dispatch_latency: Histogram,
}

impl Scheduler {
    pub fn new(max_active: usize) -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(RunQueue::default()),
            notify: Notify::new(),
            permits: Arc::new(Semaphore::new(max_active.max(1))),
            max_active: AtomicUsize::new(max_active.max(1)),
            executing: AtomicUsize::new(0),
            paused: false.into(),
            resumed: Notify::new(),
            turns: AtomicU64::new(0),
            dispatch_latency: Histogram::default(),
        })
    }

    pub fn push(&self, root: AgentId, id: AgentId, prio: u8) {
        self.queue.lock().push(root, id, prio);
        self.notify.notify_one();
    }

    pub fn queue_len(&self) -> usize {
        self.queue.lock().len
    }

    pub fn max_active(&self) -> usize {
        self.max_active.load(Ordering::Relaxed)
    }

    /// Resizes the execution pool; shrinking waits for running turns to release permits.
    pub fn set_max_active(&self, n: usize) {
        let n = n.max(1);
        let old = self.max_active.swap(n, Ordering::Relaxed);
        if n > old {
            self.permits.add_permits(n - old);
        } else if n < old {
            let p = self.permits.clone();
            tokio::spawn(async move {
                if let Ok(x) = p.acquire_many_owned((old - n) as u32).await {
                    x.forget();
                }
            });
        }
    }

    /// Stops dispatching new turns; running turns finish normally.
    pub fn pause(&self) {
        self.paused.store(true, Ordering::SeqCst);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::SeqCst);
        self.resumed.notify_waiters();
    }

    /// Dispatch loop: one permit per running turn; idle agents hold nothing.
    pub async fn run<F, Fut>(self: Arc<Self>, step: F)
    where
        F: Fn(AgentId) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let step = Arc::new(step);
        loop {
            let permit = self
                .permits
                .clone()
                .acquire_owned()
                .await
                .expect("scheduler semaphore closed");
            loop {
                let resumed = self.resumed.notified();
                if !self.paused.load(Ordering::SeqCst) {
                    break;
                }
                resumed.await;
            }
            let (id, t) = loop {
                let notified = self.notify.notified();
                if let Some(x) = self.queue.lock().pop() {
                    break x;
                }
                notified.await;
            };
            self.dispatch_latency.record(t.elapsed().as_micros() as u64);
            self.executing.fetch_add(1, Ordering::Relaxed);
            let (s, step) = (self.clone(), step.clone());
            tokio::spawn(async move {
                step(id).await;
                s.executing.fetch_sub(1, Ordering::Relaxed);
                s.turns.fetch_add(1, Ordering::Relaxed);
                drop(permit);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RunQueue;

    #[test]
    fn busy_hierarchy_cannot_starve_another() {
        let mut q = RunQueue::default();
        for i in 0..100 {
            q.push(1, 1000 + i, 100);
        }
        q.push(2, 2000, 100);
        let first: Vec<u32> = (0..2).map(|_| q.pop().unwrap().0).collect();
        assert!(
            first.contains(&2000),
            "the second hierarchy runs within the first two dispatches: {first:?}"
        );
    }

    #[test]
    fn priority_then_fifo_within_hierarchy() {
        let mut q = RunQueue::default();
        q.push(1, 10, 50);
        q.push(1, 11, 200);
        q.push(1, 12, 50);
        let order: Vec<u32> = (0..3).map(|_| q.pop().unwrap().0).collect();
        assert_eq!(order, vec![11, 10, 12]);
        assert!(q.pop().is_none());
    }

    #[test]
    fn high_priority_hierarchy_gets_proportionally_more_turns() {
        let mut q = RunQueue::default();
        for i in 0..300 {
            q.push(1, i, 255);
            q.push(2, 1000 + i, 0);
        }
        let hi = (0..100).filter(|_| q.pop().unwrap().0 < 1000).count();
        assert!(
            hi > 90,
            "priority 255 vs 0 should dominate dispatch, got {hi}/100"
        );
    }
}
