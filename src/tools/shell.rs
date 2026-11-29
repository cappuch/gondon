// Shell execution: workspace-confined cwd, scrubbed env, OS sandbox when available, timeout/cancel kill the process group.

use super::{FnTool, ToolCtx, ToolOut, tool};
use crate::agent::perm;
use serde_json::{Value, json};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

pub fn tools() -> Vec<FnTool> {
    let mut t = tool(
        "shell",
        "Run a shell command (sh -c) in the workspace. Returns exit code, stdout, stderr, duration. Writes outside the workspace and (by default) network are blocked by the sandbox.",
        json!({"type":"object","properties":{"command":{"type":"string"},"cwd":{"type":"string","description":"workspace-relative"},"timeout_s":{"type":"integer"}},"required":["command"]}),
        perm::SHELL,
        false,
        |c, a| Box::pin(shell(c, a)),
    );
    // The handler enforces the configured timeout and kills the process group itself.
    t.timeout = Duration::from_secs(3700);
    vec![t]
}

const CAP: usize = 64 * 1024;

async fn read_capped<R: AsyncRead + Unpin>(mut r: R) -> (Vec<u8>, usize) {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    let mut total = 0;
    while let Ok(n) = r.read(&mut buf).await {
        if n == 0 {
            break;
        }
        total += n;
        if out.len() < CAP {
            out.extend_from_slice(&buf[..n.min(CAP - out.len())]);
        }
    }
    (out, total)
}

fn command(ws: &Path, cwd: &Path, cmd: &str, sandbox: bool, network: bool) -> Command {
    if sandbox && cfg!(target_os = "macos") && Path::new("/usr/bin/sandbox-exec").exists() {
        let ws = ws.display();
        let net = if network { "" } else { "(deny network*)" };
        let profile = format!(
            "(version 1)(allow default)(deny file-write*)(allow file-write* (subpath \"{ws}\") (subpath \"/private/tmp\") (subpath \"/private/var/folders\") (subpath \"/dev\")){net}"
        );
        let mut c = Command::new("/usr/bin/sandbox-exec");
        c.arg("-p")
            .arg(profile)
            .arg("/bin/sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(cwd);
        return c;
    }
    if sandbox
        && cfg!(target_os = "linux")
        && let Ok(bwrap) = which("bwrap")
    {
        let mut c = Command::new(bwrap);
        c.args([
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
            "--die-with-parent",
        ]);
        c.arg("--bind").arg(ws).arg(ws);
        if !network {
            c.arg("--unshare-net");
        }
        c.arg("--chdir").arg(cwd).args(["/bin/sh", "-c", cmd]);
        return c;
    }
    let mut c = Command::new("/bin/sh");
    c.arg("-c").arg(cmd).current_dir(cwd);
    c
}

fn which(bin: &str) -> Result<std::path::PathBuf, ()> {
    std::env::var_os("PATH")
        .and_then(|p| {
            std::env::split_paths(&p)
                .map(|d| d.join(bin))
                .find(|f| f.exists())
        })
        .ok_or(())
}

async fn shell(c: ToolCtx, a: Value) -> ToolOut {
    let cfg = &c.rt.cfg.tools;
    let ws = c.rt.workspace.clone();
    let cwd = match super::fs::resolve(&ws, a["cwd"].as_str().unwrap_or(".")) {
        Ok(p) => p,
        Err(e) => return ToolOut::err(e),
    };
    let cmd = a["command"].as_str().unwrap_or("");
    let timeout = Duration::from_secs(
        a["timeout_s"]
            .as_u64()
            .unwrap_or(cfg.shell_timeout_s)
            .clamp(1, 3600),
    );
    let mut command = command(&ws, &cwd, cmd, cfg.shell_sandbox, cfg.shell_network);
    command
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into()),
        )
        .env("HOME", &ws)
        .env("TMPDIR", std::env::temp_dir())
        .env("LANG", "C.UTF-8")
        .env("TERM", "dumb")
        .env("GONDON_AGENT", c.agent.id.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    let t0 = Instant::now();
    let mut child = match command.spawn() {
        Ok(ch) => ch,
        Err(e) => return ToolOut::err(format!("spawn failed: {e}")),
    };
    let pid = child.id();
    c.rt.set_activity(&c.agent, format!("shell: {}", crate::util::clip(cmd, 80)));
    let out = tokio::spawn(read_capped(child.stdout.take().expect("piped")));
    let err = tokio::spawn(read_capped(child.stderr.take().expect("piped")));
    let status = tokio::select! {
        s = child.wait() => s.ok(),
        _ = tokio::time::sleep(timeout) => None,
        _ = c.cancel.cancelled() => None,
    };
    if status.is_none() {
        if let Some(pid) = pid {
            // Negative pid: whole process group, so grandchildren die too.
            unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        }
        let _ = child.wait().await;
    }
    let (so, so_n) = out.await.unwrap_or_default();
    let (se, se_n) = err.await.unwrap_or_default();
    let fmt = |b: Vec<u8>, n: usize| {
        let mut s = String::from_utf8_lossy(&b).into_owned();
        if n > b.len() {
            s.push_str(&format!("\n…[{} more bytes]", n - b.len()));
        }
        s
    };
    let v = json!({
        "exit_code": status.and_then(|s| s.code()),
        "killed": status.is_none(),
        "reason": if status.is_none() { if c.cancel.is_cancelled() { "cancelled" } else { "timeout" } } else { "" },
        "duration_ms": t0.elapsed().as_millis() as u64,
        "stdout": fmt(so, so_n),
        "stderr": fmt(se, se_n),
    });
    let failed = status.is_none_or(|s| !s.success());
    ToolOut {
        text: v.to_string(),
        is_error: failed,
        finish: None,
    }
}
