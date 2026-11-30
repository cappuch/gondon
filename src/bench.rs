// Benchmarks at 10/100/250/500/1000 logical agents using the scripted model (no LLM cost; measures Gondon itself).

use crate::agent::{ORCHESTRATOR, Status};
use crate::config::{Config, ProviderCfg};
use crate::irc::MailKind;
use crate::memory::{Publish, Query};
use crate::runtime::{Runtime, SpawnSpec};
use crate::scheduler::Histogram;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Process CPU time (user + system) in seconds, portable via sysinfo.
fn cpu_seconds() -> f64 {
    let pid = sysinfo::Pid::from_u32(std::process::id());
    let mut s = sysinfo::System::new();
    s.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::Some(&[pid]),
        true,
        sysinfo::ProcessRefreshKind::nothing().with_cpu(),
    );
    s.process(pid)
        .map(|p| p.accumulated_cpu_time() as f64 / 1000.0)
        .unwrap_or(0.0)
}

fn mb(b: u64) -> f64 {
    b as f64 / (1 << 20) as f64
}

fn us(x: u64) -> String {
    if x >= 10_000 {
        format!("{:.1}ms", x as f64 / 1000.0)
    } else {
        format!("{x}µs")
    }
}

struct Row {
    n: usize,
    spawn_per_s: f64,
    kb_per_agent: f64,
    run_s: f64,
    turns: u64,
    cpu_pct: f64,
    rss_peak_mb: f64,
    dispatch_p50: u64,
    dispatch_p99: u64,
    mail_per_s: f64,
    mail_p99: u64,
    search_p50: u64,
    search_p99: u64,
    db_writes_per_s: f64,
    recovery_ms: u64,
    events_per_s: f64,
    event_capacity: f64,
}

pub async fn run(args: &[String]) -> anyhow::Result<()> {
    let get = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let sizes: Vec<usize> = get("--agents")
        .unwrap_or_else(|| "10,100,250,500,1000".into())
        .split(',')
        .filter_map(|s| s.trim().parse().ok())
        .collect();
    let latency: u64 = get("--latency-ms")
        .and_then(|s| s.parse().ok())
        .unwrap_or(200);
    let max_active: usize = get("--max-active")
        .and_then(|s| s.parse().ok())
        .unwrap_or(256);
    let mut rows = vec![];
    for n in sizes {
        eprintln!("bench: {n} agents …");
        rows.push(one(n, latency, max_active).await?);
    }
    println!(
        "\n## Gondon benchmark (scripted model, {latency} ms simulated model latency, max_active {max_active})\n"
    );
    println!(
        "Host: {} {} / {} logical CPUs",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0)
    );
    println!();
    println!(
        "| agents | spawn/s | KiB/idle agent | run (s) | turns | CPU % | peak RSS MiB | dispatch p50/p99 | mail/s | mail p99 | mem search p50/p99 | DB writes/s | recovery | events/s run | event bus cap/s |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for r in rows {
        println!(
            "| {} | {:.0} | {:.1} | {:.2} | {} | {:.0} | {:.1} | {}/{} | {:.0} | {} | {}/{} | {:.0} | {}ms | {:.0} | {:.0} |",
            r.n,
            r.spawn_per_s,
            r.kb_per_agent,
            r.run_s,
            r.turns,
            r.cpu_pct,
            r.rss_peak_mb,
            us(r.dispatch_p50),
            us(r.dispatch_p99),
            r.mail_per_s,
            us(r.mail_p99),
            us(r.search_p50),
            us(r.search_p99),
            r.db_writes_per_s,
            r.recovery_ms,
            r.events_per_s,
            r.event_capacity
        );
    }
    println!(
        "\nLatencies are log2-bucket upper bounds. Run = wall time for the orchestrator to spawn N workers that each run 3 model turns (publish+search+discover, progress+DM a peer, complete) and report back."
    );
    Ok(())
}

async fn one(n: usize, latency: u64, max_active: usize) -> anyhow::Result<Row> {
    let dir = std::env::temp_dir().join(format!("gondon-bench-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut cfg = Config {
        data_dir: dir.join("data"),
        workspace: dir.join("ws"),
        ..Config::default()
    };
    cfg.providers = vec![ProviderCfg {
        latency_ms: latency,
        ..ProviderCfg::scripted()
    }];
    cfg.limits.max_agents = n * 2 + 10;
    cfg.limits.max_active = max_active;
    cfg.limits.max_children = n.max(16);
    cfg.tools.mailbox_capacity = 64;
    let rt = Runtime::open(cfg.clone(), None).await?;
    rt.start();

    // Event-bus subscriber stands in for a WebSocket client.
    let seen = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    {
        let (seen, stop, mut rx) = (seen.clone(), stop.clone(), rt.events.subscribe());
        tokio::spawn(async move {
            while !stop.load(Ordering::Relaxed) {
                match rx.recv().await {
                    Ok(_) => {
                        seen.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(k)) => {
                        seen.fetch_add(k, Ordering::Relaxed);
                    }
                    Err(_) => break,
                }
            }
        });
    }

    // 1. Spawn throughput + idle footprint: N agents blocked on a goal that never completes.
    let orch = rt.registry.get(ORCHESTRATOR).expect("orchestrator");
    // A goal with no agent that never completes: everything depending on it stays Blocked (idle).
    let gate_goal = rt.goals.next_id();
    rt.goals.insert(crate::goals::Goal {
        id: gate_goal,
        parent: None,
        title: "bench gate".into(),
        criteria: String::new(),
        agent_id: None,
        status: crate::goals::GoalStatus::Active,
        priority: 0,
        progress: 0.0,
        deps: vec![],
        deadline: None,
        result: None,
        error: None,
        created_at: crate::util::now_ms(),
        retries: 0,
        max_retries: 0,
    });
    rt.store.flush();
    let rss0 = crate::api::process_rss();
    let t = Instant::now();
    let specs = (0..n)
        .map(|i| SpawnSpec {
            name: Some(format!("idle-{i}")),
            objective: format!("idle agent {i}"),
            depends_on: vec![gate_goal],
            ..Default::default()
        })
        .collect();
    let idle = rt.spawn(&orch, specs).map_err(anyhow::Error::msg)?;
    rt.store.flush();
    let spawn_per_s = n as f64 / t.elapsed().as_secs_f64();
    let kb_per_agent = (crate::api::process_rss().saturating_sub(rss0)) as f64 / 1024.0 / n as f64;

    // 2. Messaging: 32 DMs into each idle agent's bounded mailbox, then drain.
    let ids: Vec<u32> = idle
        .iter()
        .map(|v| v["agent_id"].as_u64().unwrap() as u32)
        .collect();
    let lat = Histogram::default();
    let t = Instant::now();
    let mut sent = 0u64;
    for round in 0..32 {
        for (k, id) in ids.iter().enumerate() {
            let from = ids[(k + 1) % ids.len()];
            let s = Instant::now();
            if rt
                .send(
                    Some(from),
                    &format!("agent:{id}"),
                    MailKind::Dm,
                    format!("round {round} hello"),
                    None,
                )
                .is_ok()
            {
                sent += 1;
            }
            lat.record(s.elapsed().as_micros() as u64);
        }
    }
    let mail_per_s = sent as f64 / t.elapsed().as_secs_f64();
    for id in &ids {
        rt.terminate(*id, "bench cleanup");
    }

    // 3. Full run through the orchestrator.
    rt.sched.dispatch_latency.reset();
    let peak = Arc::new(AtomicU64::new(0));
    let sampling = Arc::new(AtomicBool::new(true));
    {
        let (peak, sampling) = (peak.clone(), sampling.clone());
        tokio::spawn(async move {
            while sampling.load(Ordering::Relaxed) {
                let r = tokio::task::spawn_blocking(crate::api::process_rss)
                    .await
                    .unwrap_or(0);
                peak.fetch_max(r, Ordering::Relaxed);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
    }
    let (ev0, w0, turns0, cpu0) = (
        seen.load(Ordering::Relaxed),
        rt.store.writes.load(Ordering::Relaxed),
        rt.sched.turns.load(Ordering::Relaxed),
        cpu_seconds(),
    );
    let t = Instant::now();
    rt.user_chat(format!("bench {n}"));
    loop {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let workers_done = rt
            .goals
            .list()
            .iter()
            .filter(|g| g.title.starts_with("Benchmark task"))
            .filter(|g| g.status.terminal())
            .count();
        let o = orch.state.lock().status;
        if workers_done >= n
            && o == Status::Waiting
            && rt.sched.queue_len() == 0
            && rt.sched.executing.load(Ordering::Relaxed) == 0
        {
            break;
        }
        anyhow::ensure!(
            t.elapsed() < Duration::from_secs(600),
            "bench run timed out"
        );
    }
    let run = t.elapsed().as_secs_f64();
    let cpu = cpu_seconds() - cpu0;
    sampling.store(false, Ordering::Relaxed);
    let failed = rt
        .goals
        .list()
        .iter()
        .filter(|g| {
            g.title.starts_with("Benchmark task") && g.status != crate::goals::GoalStatus::Completed
        })
        .count();
    anyhow::ensure!(failed == 0, "{failed} workers did not complete");
    let turns = rt.sched.turns.load(Ordering::Relaxed) - turns0;
    let events_per_s = (seen.load(Ordering::Relaxed) - ev0) as f64 / run;
    rt.store.flush();
    let db_writes_per_s = (rt.store.writes.load(Ordering::Relaxed) - w0) as f64 / run;

    // 4. Memory search over N findings + 5000 synthetic entries.
    for chunk in (0..5000).collect::<Vec<usize>>().chunks(256) {
        futures::future::join_all(chunk.iter().map(|&i| {
            rt.memory.publish(Publish {
                kind: "fact".into(),
                title: format!("synthetic fact {i}"),
                content: format!(
                    "Observation {i}: the value of parameter p{} under regime {} is {}",
                    i % 97,
                    i % 13,
                    i * 31 % 1009
                ),
                tags: vec!["synthetic".into()],
                source: None,
                goal: None,
                confidence: None,
                supersedes: None,
            })
        }))
        .await;
    }
    let sh = Histogram::default();
    for i in 0..300 {
        let s = Instant::now();
        rt.memory
            .search(
                Query {
                    query: format!("value of parameter p{} regime {}", i % 97, i % 13),
                    limit: Some(8),
                    ..Default::default()
                },
                None,
            )
            .await?;
        sh.record(s.elapsed().as_micros() as u64);
    }
    stop.store(true, Ordering::Relaxed);

    // 5. Event fan-out capacity: one WS-like subscriber draining 200k events.
    let bus = crate::events::EventBus::new();
    let mut rx = bus.subscribe();
    let drain = tokio::spawn(async move {
        let mut got = 0u64;
        loop {
            match rx.recv().await {
                Ok(_) => got += 1,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(_) => return got,
            }
        }
    });
    let t = Instant::now();
    for i in 0..200_000u32 {
        bus.emit(
            "agent",
            Some(i % 1000),
            serde_json::json!({"id": i % 1000, "status": "executing"}),
        );
        if i % 4096 == 0 {
            tokio::task::yield_now().await;
        }
    }
    drop(bus);
    let delivered = drain.await.unwrap_or(0);
    let event_capacity = delivered as f64 / t.elapsed().as_secs_f64();

    // 5. Recovery: reopen the same database in a fresh runtime (not started).
    rt.store.flush();
    let rt2 = Runtime::open(cfg, None).await?;
    let recovery_ms = rt2.recovery_ms.load(Ordering::Relaxed);
    anyhow::ensure!(
        rt2.registry.len() == rt.registry.len(),
        "recovery lost agents: {} vs {}",
        rt2.registry.len(),
        rt.registry.len()
    );

    let row = Row {
        n,
        spawn_per_s,
        kb_per_agent,
        run_s: run,
        turns,
        cpu_pct: cpu / run * 100.0,
        rss_peak_mb: mb(peak.load(Ordering::Relaxed)),
        dispatch_p50: rt.sched.dispatch_latency.quantile(0.5),
        dispatch_p99: rt.sched.dispatch_latency.quantile(0.99),
        mail_per_s,
        mail_p99: lat.quantile(0.99),
        search_p50: sh.quantile(0.5),
        search_p99: sh.quantile(0.99),
        db_writes_per_s,
        recovery_ms,
        events_per_s,
        event_capacity,
    };
    let _ = std::fs::remove_dir_all(&dir);
    Ok(row)
}
