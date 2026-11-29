// Recursive goal hierarchy with dependencies (acyclic by construction and by check), progress, deadlines, retries.

use crate::agent::AgentId;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    Pending,
    Blocked,
    Active,
    Completed,
    Failed,
    Cancelled,
}

impl GoalStatus {
    pub fn terminal(self) -> bool {
        matches!(
            self,
            GoalStatus::Completed | GoalStatus::Failed | GoalStatus::Cancelled
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Goal {
    pub id: u64,
    pub parent: Option<u64>,
    pub title: String,
    pub criteria: String,
    pub agent_id: Option<AgentId>,
    pub status: GoalStatus,
    pub priority: u8,
    pub progress: f32,
    pub deps: Vec<u64>,
    /// Epoch ms.
    pub deadline: Option<i64>,
    pub result: Option<Value>,
    pub error: Option<String>,
    pub created_at: i64,
    pub retries: u32,
    pub max_retries: u32,
}

pub struct Goals {
    pub map: RwLock<HashMap<u64, Goal>>,
    next: AtomicU64,
}

pub enum DepState {
    Ready,
    Waiting,
    Failed(u64),
}

impl Goals {
    pub fn new() -> Self {
        Self {
            map: RwLock::new(HashMap::new()),
            next: AtomicU64::new(1),
        }
    }

    pub fn next_id(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    pub fn bump(&self, seen: u64) {
        self.next.fetch_max(seen + 1, Ordering::Relaxed);
    }

    pub fn get(&self, id: u64) -> Option<Goal> {
        self.map.read().get(&id).cloned()
    }

    /// Rejects deps that are unknown, ancestors of `goal` (would deadlock parent/child), or that create a cycle.
    pub fn validate_deps(
        &self,
        goal: Option<u64>,
        parent: Option<u64>,
        deps: &[u64],
    ) -> Result<(), String> {
        let m = self.map.read();
        let mut forbidden = parent
            .map(|p| self_and_ancestors(&m, p))
            .unwrap_or_default();
        if let Some(g) = goal {
            forbidden.insert(g);
        }
        for d in deps {
            if !m.contains_key(d) {
                return Err(format!("unknown goal {d}"));
            }
            if forbidden.contains(d) {
                return Err(format!(
                    "goal {d} is an ancestor; depending on it would deadlock"
                ));
            }
            if let Some(g) = goal
                && reaches(&m, *d, g)
            {
                return Err(format!("dependency on {d} would create a cycle"));
            }
        }
        Ok(())
    }

    pub fn dep_state(&self, deps: &[u64]) -> DepState {
        let m = self.map.read();
        let mut ready = true;
        for d in deps {
            match m.get(d).map(|g| g.status) {
                Some(GoalStatus::Completed) => {}
                Some(GoalStatus::Failed | GoalStatus::Cancelled) | None => {
                    return DepState::Failed(*d);
                }
                _ => ready = false,
            }
        }
        if ready {
            DepState::Ready
        } else {
            DepState::Waiting
        }
    }

    /// Goals that list `id` as a dependency and are still blocked.
    pub fn dependents(&self, id: u64) -> Vec<Goal> {
        self.map
            .read()
            .values()
            .filter(|g| g.deps.contains(&id) && !g.status.terminal())
            .cloned()
            .collect()
    }

    pub fn update<R>(&self, id: u64, f: impl FnOnce(&mut Goal) -> R) -> Option<(R, Goal)> {
        let mut m = self.map.write();
        let g = m.get_mut(&id)?;
        let r = f(g);
        Some((r, g.clone()))
    }

    pub fn insert(&self, g: Goal) {
        self.map.write().insert(g.id, g);
    }

    pub fn list(&self) -> Vec<Goal> {
        let mut v: Vec<Goal> = self.map.read().values().cloned().collect();
        v.sort_by_key(|g| g.id);
        v
    }

    pub fn counts(&self) -> (usize, usize, usize, usize) {
        let m = self.map.read();
        let (mut a, mut c, mut f) = (0, 0, 0);
        for g in m.values() {
            match g.status {
                GoalStatus::Completed => c += 1,
                GoalStatus::Failed | GoalStatus::Cancelled => f += 1,
                _ => a += 1,
            }
        }
        (m.len(), a, c, f)
    }
}

fn self_and_ancestors(m: &HashMap<u64, Goal>, id: u64) -> HashSet<u64> {
    let mut out = HashSet::from([id]);
    let mut cur = m.get(&id).and_then(|g| g.parent);
    while let Some(p) = cur {
        if !out.insert(p) {
            break;
        }
        cur = m.get(&p).and_then(|g| g.parent);
    }
    out
}

/// DFS over dependency edges: does `from` (transitively) depend on `to`?
fn reaches(m: &HashMap<u64, Goal>, from: u64, to: u64) -> bool {
    let mut stack = vec![from];
    let mut seen = HashSet::new();
    while let Some(g) = stack.pop() {
        if g == to {
            return true;
        }
        if seen.insert(g)
            && let Some(x) = m.get(&g)
        {
            stack.extend(&x.deps);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goal(id: u64, parent: Option<u64>, deps: Vec<u64>) -> Goal {
        Goal {
            id,
            parent,
            title: String::new(),
            criteria: String::new(),
            agent_id: None,
            status: GoalStatus::Pending,
            priority: 0,
            progress: 0.0,
            deps,
            deadline: None,
            result: None,
            error: None,
            created_at: 0,
            retries: 0,
            max_retries: 0,
        }
    }

    #[test]
    fn rejects_cycles_and_ancestor_deps() {
        let g = Goals::new();
        g.insert(goal(1, None, vec![]));
        g.insert(goal(2, Some(1), vec![]));
        g.insert(goal(3, Some(1), vec![2]));
        g.insert(goal(4, Some(2), vec![]));
        assert!(
            g.validate_deps(None, Some(1), &[2, 3]).is_ok(),
            "siblings are fine"
        );
        assert!(
            g.validate_deps(None, Some(2), &[1]).is_err(),
            "grandparent dep deadlocks"
        );
        assert!(
            g.validate_deps(None, Some(4), &[2]).is_err(),
            "parent dep deadlocks"
        );
        assert!(
            g.validate_deps(Some(2), Some(1), &[3]).is_err(),
            "2 <- 3 <- 2 is a cycle"
        );
        assert!(g.validate_deps(None, Some(1), &[99]).is_err());
    }
}
