// Gondon CLI: `serve` runs the orchestrator + web GUI; `bench` measures framework overhead with the scripted model.

mod agent;
mod api;
mod bench;
mod config;
mod events;
mod goals;
mod irc;
mod memory;
mod model;
mod prompts;
mod runtime;
#[cfg(windows)]
mod sandbox_win;
mod scheduler;
mod store;
#[cfg(test)]
mod tests;
mod tools;
mod util;

use config::Config;
use std::path::PathBuf;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn main() -> anyhow::Result<()> {
    // Sandbox launcher: no runtime, no logging; just the sandboxed command's exit code.
    #[cfg(windows)]
    {
        let args: Vec<String> = std::env::args().collect();
        if args.get(1).map(String::as_str) == Some(sandbox_win::LAUNCHER_ARG) {
            std::process::exit(sandbox_win::launch(&args[2..]).unwrap_or_else(|e| {
                eprintln!("gondon sandbox: {e}");
                126
            }));
        }
    }
    run()
}

#[tokio::main]
async fn run() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "gondon=info".into()),
        )
        .init();
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("serve") | None => serve(&args).await,
        Some("bench") => bench::run(&args).await,
        Some("example-config") => {
            print!("{}", include_str!("../gondon.example.toml"));
            Ok(())
        }
        Some(other) => anyhow::bail!("unknown command {other}; use serve | bench | example-config"),
    }
}

async fn serve(args: &[String]) -> anyhow::Result<()> {
    let path = arg(args, "--config")
        .map(PathBuf::from)
        .unwrap_or_else(|| "gondon.toml".into());
    // A missing config must not silently fall back to the scripted benchmark model: it looks like a broken LLM.
    anyhow::ensure!(
        path.exists(),
        "{} not found. Create one (`gondon example-config > gondon.toml`) or pass --config <path>",
        path.display()
    );
    let cfg = Config::load(&path)?;
    let bind = arg(args, "--bind").unwrap_or_else(|| cfg.bind.clone());
    let rt = runtime::Runtime::open(cfg, None).await?;
    rt.start();
    api::start_stats(rt.clone());
    let listener = tokio::net::TcpListener::bind(&bind).await?;
    tracing::info!("Gondon listening on http://{bind}");
    let store = rt.store.clone();
    axum::serve(listener, api::router(rt))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    store.flush();
    Ok(())
}
