//! `gondon gate`: a PIN-gated reverse proxy for exposing a running Gondon publicly without restarting it.
//!
//! The gate reads each new connection's HTTP request head and:
//! - for `POST /auth` checks the PIN and, on success, issues an HttpOnly session cookie;
//! - with a valid session cookie, opens a TCP connection upstream, replays the head, and splices the two
//!   sockets together (so WebSockets, SSE and keep-alive pass through untouched);
//! - otherwise answers itself: the PIN page for browser navigations, 401 for API/WebSocket paths.
//!
//! Brute force is bounded: 5 failures per IP lock that IP for 15 minutes, and at most 30 failures per
//! minute are accepted globally (a 6-digit PIN would otherwise fall to a botnet in hours).
//! Plain HTTP: the PIN and cookie cross the network unencrypted; put TLS in front for anything sensitive.

use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const COOKIE: &str = "gondon_gate";
const MAX_HEAD: usize = 32 * 1024;
const IP_FAILS: u32 = 5;
const IP_LOCK: Duration = Duration::from_secs(15 * 60);
const GLOBAL_FAILS_PER_MIN: usize = 30;
const SESSION_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
const LOGIN: &str = include_str!("../web/login.html");

pub struct Gate {
    pin: String,
    upstream: String,
    sessions: Mutex<HashMap<String, Instant>>,
    fails: Mutex<HashMap<IpAddr, (u32, Instant)>>,
    recent_fails: Mutex<Vec<Instant>>,
}

pub async fn run(args: &[String]) -> anyhow::Result<()> {
    let arg = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let listen = arg("--listen").unwrap_or_else(|| "0.0.0.0:8080".into());
    let upstream = arg("--upstream").unwrap_or_else(|| "127.0.0.1:7777".into());
    // From the environment, not argv: argv is visible to every user via `ps`.
    let pin = std::env::var("GONDON_PIN").map_err(|_| anyhow::anyhow!("set GONDON_PIN"))?;
    anyhow::ensure!(
        pin.len() >= 4 && pin.bytes().all(|b| b.is_ascii_digit()),
        "GONDON_PIN must be at least 4 digits"
    );
    let gate = Arc::new(Gate {
        pin,
        upstream,
        sessions: Mutex::new(HashMap::new()),
        fails: Mutex::new(HashMap::new()),
        recent_fails: Mutex::new(Vec::new()),
    });
    let listener = TcpListener::bind(&listen).await?;
    tracing::info!("gate on http://{listen} -> {}", gate.upstream);
    serve(gate, listener).await
}

pub async fn serve(gate: Arc<Gate>, listener: TcpListener) -> anyhow::Result<()> {
    loop {
        let (sock, peer) = listener.accept().await?;
        let gate = gate.clone();
        tokio::spawn(async move {
            if let Err(e) = gate.handle(sock, peer).await {
                tracing::debug!(%peer, "gate connection: {e}");
            }
        });
    }
}

struct Head {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    /// Bytes read past the head (start of the body, or a pipelined request).
    rest: Vec<u8>,
}

impl Head {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    fn cookie(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("cookie"))
            .flat_map(|(_, v)| v.split(';'))
            .filter_map(|c| c.trim().split_once('='))
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v)
    }
}

async fn read_head(sock: &mut TcpStream) -> anyhow::Result<Option<(Head, Vec<u8>)>> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    loop {
        let n = sock.read(&mut chunk).await?;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let raw_len = end + 4;
            let text = std::str::from_utf8(&buf[..end])?;
            let mut lines = text.split("\r\n");
            let mut first = lines.next().unwrap_or("").split(' ');
            let method = first.next().unwrap_or("").to_string();
            let path = first.next().unwrap_or("/").to_string();
            let headers = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                .collect();
            let head = Head {
                method,
                path,
                headers,
                rest: buf[raw_len..].to_vec(),
            };
            return Ok(Some((head, buf)));
        }
        anyhow::ensure!(buf.len() <= MAX_HEAD, "request head too large");
    }
}

fn token() -> String {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("OS randomness");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// Compares without an early exit, so response timing doesn't reveal how many leading digits matched.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

impl Gate {
    fn authed(&self, head: &Head) -> bool {
        let Some(tok) = head.cookie(COOKIE) else {
            return false;
        };
        let mut s = self.sessions.lock();
        s.retain(|_, t| t.elapsed() < SESSION_TTL);
        s.contains_key(tok)
    }

    /// None if allowed to try; Some(seconds) if locked out.
    fn locked(&self, ip: IpAddr) -> Option<u64> {
        let mut f = self.fails.lock();
        match f.get(&ip) {
            Some((n, at)) if *n >= IP_FAILS && at.elapsed() < IP_LOCK => {
                Some((IP_LOCK - at.elapsed()).as_secs())
            }
            Some((_, at)) if at.elapsed() >= IP_LOCK => {
                f.remove(&ip);
                None
            }
            _ => None,
        }
        .or_else(|| {
            let mut r = self.recent_fails.lock();
            r.retain(|t| t.elapsed() < Duration::from_secs(60));
            (r.len() >= GLOBAL_FAILS_PER_MIN).then_some(60)
        })
    }

    fn record_fail(&self, ip: IpAddr) {
        let mut f = self.fails.lock();
        let e = f.entry(ip).or_insert((0, Instant::now()));
        e.0 += 1;
        e.1 = Instant::now();
        self.recent_fails.lock().push(Instant::now());
    }

    async fn handle(self: Arc<Self>, mut sock: TcpStream, peer: SocketAddr) -> anyhow::Result<()> {
        let Some((head, raw)) = read_head(&mut sock).await? else {
            return Ok(());
        };
        if head.method == "POST" && head.path == "/auth" {
            return self.auth(sock, peer.ip(), head).await;
        }
        if self.authed(&head) {
            let mut up = match TcpStream::connect(&self.upstream).await {
                Ok(up) => up,
                Err(e) => {
                    let body = format!("Gondon is not reachable behind the gate ({e}).");
                    return respond(
                        &mut sock,
                        "502 Bad Gateway",
                        "text/plain; charset=utf-8",
                        &[],
                        body.as_bytes(),
                    )
                    .await;
                }
            };
            up.write_all(&raw).await?;
            tokio::io::copy_bidirectional(&mut sock, &mut up).await?;
            return Ok(());
        }
        let api = head.path.starts_with("/api") || head.path.starts_with("/ws");
        if api || head.method != "GET" {
            respond(
                &mut sock,
                "401 Unauthorized",
                "application/json",
                &[],
                br#"{"error":"locked"}"#,
            )
            .await
        } else {
            // Any navigation gets the PIN page at the same URL; after unlocking it reloads into the app.
            respond(
                &mut sock,
                "200 OK",
                "text/html; charset=utf-8",
                &[],
                LOGIN.as_bytes(),
            )
            .await
        }
    }

    async fn auth(&self, mut sock: TcpStream, ip: IpAddr, head: Head) -> anyhow::Result<()> {
        if let Some(wait) = self.locked(ip) {
            let body = format!(
                r#"{{"error":"Too many attempts. Try again in {} min."}}"#,
                wait.div_ceil(60)
            );
            return respond(
                &mut sock,
                "429 Too Many Requests",
                "application/json",
                &[],
                body.as_bytes(),
            )
            .await;
        }
        let len: usize = head
            .header("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
            .min(1024);
        let mut body = head.rest.clone();
        while body.len() < len {
            let mut chunk = [0u8; 1024];
            let n = sock.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..n]);
        }
        body.truncate(len);
        let pin = serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["pin"].as_str().map(str::to_string))
            .unwrap_or_default();
        if !same(&pin, &self.pin) {
            self.record_fail(ip);
            tracing::warn!(%ip, "gate: wrong PIN");
            return respond(
                &mut sock,
                "403 Forbidden",
                "application/json",
                &[],
                br#"{"error":"Wrong PIN"}"#,
            )
            .await;
        }
        self.fails.lock().remove(&ip);
        let tok = token();
        self.sessions.lock().insert(tok.clone(), Instant::now());
        tracing::info!(%ip, "gate: unlocked");
        let cookie = format!(
            "Set-Cookie: {COOKIE}={tok}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
            SESSION_TTL.as_secs()
        );
        respond(
            &mut sock,
            "200 OK",
            "application/json",
            &[&cookie],
            br#"{"ok":true}"#,
        )
        .await
    }
}

async fn respond(
    sock: &mut TcpStream,
    status: &str,
    ctype: &str,
    extra: &[&str],
    body: &[u8],
) -> anyhow::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    for h in extra {
        head.push_str(h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    sock.write_all(head.as_bytes()).await?;
    sock.write_all(body).await?;
    sock.shutdown().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn spawn_gate(upstream: String) -> String {
        let gate = Arc::new(Gate {
            pin: "123321".into(),
            upstream,
            sessions: Mutex::new(HashMap::new()),
            fails: Mutex::new(HashMap::new()),
            recent_fails: Mutex::new(Vec::new()),
        });
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap().to_string();
        tokio::spawn(serve(gate, l));
        addr
    }

    #[tokio::test]
    async fn pin_unlocks_proxy_and_brute_force_locks_out() {
        // Upstream stands in for Gondon.
        let up = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = up.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = up.accept().await.unwrap();
                tokio::spawn(async move {
                    let _ = read_head(&mut s).await;
                    let _ = respond(
                        &mut s,
                        "200 OK",
                        "application/json",
                        &[],
                        br#"{"upstream":true}"#,
                    )
                    .await;
                });
            }
        });
        let base = format!("http://{}", spawn_gate(up_addr).await);
        let c = reqwest::Client::new();

        let r = c.get(format!("{base}/api/stats")).send().await.unwrap();
        assert_eq!(r.status(), 401, "API is locked without a session");
        let page = c
            .get(format!("{base}/"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(page.contains("Enter PIN"), "navigation gets the PIN page");

        let bad = c
            .post(format!("{base}/auth"))
            .json(&serde_json::json!({"pin": "000000"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 403);

        let ok = c
            .post(format!("{base}/auth"))
            .json(&serde_json::json!({"pin": "123321"}))
            .send()
            .await
            .unwrap();
        assert_eq!(ok.status(), 200);
        let cookie = ok.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert!(
            cookie.starts_with("gondon_gate=") && cookie.len() > 60,
            "{cookie}"
        );

        let r = c
            .get(format!("{base}/api/stats"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.text().await.unwrap(),
            r#"{"upstream":true}"#,
            "session is proxied upstream"
        );
        let forged = c
            .get(format!("{base}/api/stats"))
            .header("cookie", "gondon_gate=deadbeef")
            .send()
            .await
            .unwrap();
        assert_eq!(forged.status(), 401, "unknown tokens are rejected");

        for _ in 0..IP_FAILS {
            c.post(format!("{base}/auth"))
                .json(&serde_json::json!({"pin": "111111"}))
                .send()
                .await
                .unwrap();
        }
        let locked = c
            .post(format!("{base}/auth"))
            .json(&serde_json::json!({"pin": "123321"}))
            .send()
            .await
            .unwrap();
        assert_eq!(
            locked.status(),
            429,
            "even the right PIN is refused during lockout"
        );
    }
}
