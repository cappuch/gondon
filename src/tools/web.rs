// Web tools: DuckDuckGo HTML search and SSRF-guarded page retrieval with readable-text extraction.

use super::{FnTool, ToolCtx, ToolOut, tool};
use crate::agent::perm;
use scraper::{ElementRef, Html, Selector};
use serde_json::{Value, json};
use std::net::{IpAddr, SocketAddr};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::Semaphore;
use url::Url;

const UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";

pub fn tools() -> Vec<FnTool> {
    vec![
        tool(
            "web_search",
            "Search the web via DuckDuckGo. Returns titles, URLs and snippets.",
            json!({"type":"object","properties":{"query":{"type":"string"},"max_results":{"type":"integer"}},"required":["query"]}),
            perm::NETWORK,
            true,
            |c, a| Box::pin(search(c, a)),
        ),
        tool(
            "fetch_url",
            "Fetch a web page and return its readable text (title, main content) plus outgoing links. Follows up to 5 redirects.",
            json!({"type":"object","properties":{"url":{"type":"string"},"max_chars":{"type":"integer"},"links":{"type":"boolean","description":"include links (default true)"}},"required":["url"]}),
            perm::NETWORK,
            true,
            |c, a| Box::pin(fetch(c, a)),
        ),
    ]
}

static DDG: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .user_agent(UA)
        .timeout(Duration::from_secs(20))
        .build()
        .expect("http client")
});

/// DuckDuckGo throttles aggressive clients; a few concurrent searches across all agents is the polite ceiling.
static DDG_GATE: Semaphore = Semaphore::const_new(3);

fn sel(s: &str) -> Selector {
    Selector::parse(s).expect("static selector")
}

fn text_of(e: ElementRef) -> String {
    e.text()
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// DDG wraps result links as //duckduckgo.com/l/?uddg=<encoded target>.
fn unwrap_ddg(href: &str) -> String {
    let abs = if href.starts_with("//") {
        format!("https:{href}")
    } else {
        href.to_string()
    };
    Url::parse(&abs)
        .ok()
        .and_then(|u| {
            u.query_pairs()
                .find(|(k, _)| k == "uddg")
                .map(|(_, v)| v.into_owned())
        })
        .unwrap_or(abs)
}

pub fn parse_ddg(html: &str, max: usize) -> Vec<Value> {
    let doc = Html::parse_document(html);
    let (res, a, snip) = (sel(".result"), sel("a.result__a"), sel(".result__snippet"));
    doc.select(&res)
        .filter(|r| !r.value().classes().any(|c| c == "result--ad"))
        .filter_map(|r| {
            let link = r.select(&a).next()?;
            let url = unwrap_ddg(link.value().attr("href")?);
            Some(json!({"title": text_of(link), "url": url, "snippet": r.select(&snip).next().map(text_of).unwrap_or_default()}))
        })
        .take(max)
        .collect()
}

async fn search(c: ToolCtx, a: Value) -> ToolOut {
    let q = a["query"].as_str().unwrap_or("").trim().to_string();
    if q.is_empty() {
        return ToolOut::err("empty query".into());
    }
    let max = a["max_results"].as_u64().unwrap_or(8).clamp(1, 25) as usize;
    c.rt.set_activity(
        &c.agent,
        format!("searching: {}", crate::util::clip(&q, 80)),
    );
    let _g = DDG_GATE.acquire().await;
    let resp = DDG
        .post("https://html.duckduckgo.com/html/")
        .form(&[("q", q.as_str()), ("kl", "wt-wt")])
        .send()
        .await;
    let html = match resp {
        Ok(r) if r.status().is_success() => r.text().await.unwrap_or_default(),
        Ok(r) => return ToolOut::err(format!("duckduckgo returned HTTP {}", r.status())),
        Err(e) => return ToolOut::err(format!("duckduckgo request failed: {e}")),
    };
    let results = parse_ddg(&html, max);
    if results.is_empty() && html.contains("anomaly") {
        return ToolOut::err(
            "duckduckgo rate-limited this client; retry later or narrow the query".into(),
        );
    }
    ToolOut::json(json!({"query": q, "results": results}))
}

fn forbidden(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_private()
                || v.is_loopback()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || v.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || o[0] >= 240
        }
        IpAddr::V6(v) => {
            if let Some(m) = v.to_ipv4_mapped() {
                return forbidden(IpAddr::V4(m));
            }
            let s = v.segments();
            v.is_loopback()
                || v.is_unspecified()
                || v.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Resolves and vets the host; the request is pinned to the vetted address so DNS rebinding cannot swap it.
async fn vet(u: &Url, allow_private: bool) -> Result<SocketAddr, String> {
    if !matches!(u.scheme(), "http" | "https") {
        return Err(format!("scheme {} not allowed", u.scheme()));
    }
    let host = u.host_str().ok_or("url has no host")?;
    let port = u.port_or_known_default().unwrap_or(443);
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("dns {host}: {e}"))?
        .collect();
    let addr = *addrs
        .first()
        .ok_or_else(|| format!("dns {host}: no address"))?;
    if !allow_private && addrs.iter().any(|a| forbidden(a.ip())) {
        return Err(format!(
            "{host} resolves to a private/internal address; blocked"
        ));
    }
    Ok(addr)
}

async fn fetch(c: ToolCtx, a: Value) -> ToolOut {
    let cfg = &c.rt.cfg.tools;
    let max_chars = a["max_chars"]
        .as_u64()
        .unwrap_or(20_000)
        .clamp(500, 200_000) as usize;
    let mut url = match Url::parse(a["url"].as_str().unwrap_or("")) {
        Ok(u) => u,
        Err(e) => return ToolOut::err(format!("bad url: {e}")),
    };
    c.rt.set_activity(
        &c.agent,
        format!("fetching {}", crate::util::clip(url.as_str(), 100)),
    );
    let mut resp = None;
    for _ in 0..=5 {
        let addr = match vet(&url, cfg.fetch_allow_private).await {
            Ok(a) => a,
            Err(e) => return ToolOut::err(e),
        };
        let host = url.host_str().unwrap_or_default().to_string();
        let client = match reqwest::Client::builder()
            .user_agent(UA)
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(30))
            .resolve(&host, addr)
            .build()
        {
            Ok(c) => c,
            Err(e) => return ToolOut::err(e.to_string()),
        };
        let r = match client.get(url.clone()).send().await {
            Ok(r) => r,
            Err(e) => return ToolOut::err(format!("request failed: {e}")),
        };
        if r.status().is_redirection() {
            let Some(loc) = r.headers().get("location").and_then(|l| l.to_str().ok()) else {
                return ToolOut::err("redirect without location".into());
            };
            url = match url.join(loc) {
                Ok(u) => u,
                Err(e) => return ToolOut::err(format!("bad redirect: {e}")),
            };
            continue;
        }
        resp = Some(r);
        break;
    }
    let Some(mut r) = resp else {
        return ToolOut::err("too many redirects".into());
    };
    let status = r.status();
    let ctype = r
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut body = Vec::new();
    loop {
        match r.chunk().await {
            Ok(Some(ch)) => {
                body.extend_from_slice(&ch);
                if body.len() > cfg.fetch_max_bytes {
                    body.truncate(cfg.fetch_max_bytes);
                    break;
                }
            }
            Ok(None) => break,
            Err(e) => return ToolOut::err(format!("read failed: {e}")),
        }
    }
    let raw = String::from_utf8_lossy(&body).into_owned();
    let mut v = if ctype.contains("html") || raw.trim_start().starts_with('<') {
        let (title, text, links) = extract(&raw, &url);
        let mut v = json!({"title": title, "text": crate::util::clip_note(text, max_chars)});
        if a["links"].as_bool() != Some(false) {
            v["links"] = json!(links.into_iter().take(60).collect::<Vec<_>>());
        }
        v
    } else {
        json!({"text": crate::util::clip_note(raw, max_chars)})
    };
    v["url"] = json!(url.as_str());
    v["status"] = json!(status.as_u16());
    v["content_type"] = json!(ctype);
    ToolOut {
        text: v.to_string(),
        is_error: !status.is_success(),
        finish: None,
    }
}

const SKIP: &[&str] = &[
    "script", "style", "noscript", "nav", "footer", "header", "aside", "form", "svg", "iframe",
    "template",
];
const BLOCK: &[&str] = &[
    "p",
    "div",
    "section",
    "article",
    "li",
    "tr",
    "br",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "pre",
    "blockquote",
    "table",
    "ul",
    "ol",
    "dd",
    "dt",
];

/// Readable text: prefer <main>/<article>, drop chrome (nav/footer/scripts), keep block structure and code.
pub fn extract(html: &str, base: &Url) -> (String, String, Vec<Value>) {
    let doc = Html::parse_document(html);
    let title = doc
        .select(&sel("title"))
        .next()
        .map(text_of)
        .unwrap_or_default();
    let root = doc
        .select(&sel("main"))
        .next()
        .or_else(|| doc.select(&sel("article")).next())
        .or_else(|| doc.select(&sel("body")).next())
        .unwrap_or_else(|| doc.root_element());
    let mut out = String::new();
    walk(root, &mut out);
    let text = out
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let mut seen = std::collections::HashSet::new();
    let links = root
        .select(&sel("a[href]"))
        .filter_map(|a| {
            let u = base.join(a.value().attr("href")?).ok()?;
            if !matches!(u.scheme(), "http" | "https") || !seen.insert(u.as_str().to_string()) {
                return None;
            }
            Some(json!({"text": crate::util::clip(&text_of(a), 100), "url": u.as_str()}))
        })
        .collect();
    (title, text, links)
}

fn walk(e: ElementRef, out: &mut String) {
    for child in e.children() {
        if let Some(el) = ElementRef::wrap(child) {
            let name = el.value().name();
            if SKIP.contains(&name) {
                continue;
            }
            let block = BLOCK.contains(&name);
            if block {
                out.push('\n');
            }
            if name == "pre" {
                out.push_str(&el.text().collect::<String>());
            } else {
                if name.len() == 2 && name.starts_with('h') {
                    out.push_str("## ");
                }
                walk(el, out);
            }
            if block {
                out.push('\n');
            }
        } else if let Some(t) = child.value().as_text() {
            let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
            if !t.is_empty() {
                if !out.ends_with(['\n', ' ']) && !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&t);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssrf_ranges_blocked() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(forbidden(ip.parse().unwrap()), "{ip} must be blocked");
        }
        for ip in ["1.1.1.1", "93.184.216.34", "2606:4700::1111"] {
            assert!(!forbidden(ip.parse().unwrap()), "{ip} must be allowed");
        }
    }

    #[test]
    fn ddg_results_unwrapped() {
        let html = r#"<div class="result"><a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Fa%3Fb%3D1&rut=x">Example <b>A</b></a><a class="result__snippet">snip text</a></div>
                      <div class="result result--ad"><a class="result__a" href="https://ads.example">Ad</a></div>"#;
        let r = parse_ddg(html, 10);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0]["url"], "https://example.com/a?b=1");
        assert_eq!(r[0]["title"], "Example A");
        assert_eq!(r[0]["snippet"], "snip text");
    }

    #[test]
    fn extract_drops_chrome_keeps_main() {
        let html = "<html><head><title>T</title><script>evil()</script></head><body><nav>menu</nav><main><h1>Head</h1><p>Body <a href='/x'>link</a></p><pre>code  here</pre></main><footer>foot</footer></body></html>";
        let (title, text, links) = extract(html, &Url::parse("https://e.com/d/").unwrap());
        assert_eq!(title, "T");
        assert!(
            text.contains("## Head") && text.contains("Body link") && text.contains("code  here")
        );
        assert!(!text.contains("menu") && !text.contains("foot") && !text.contains("evil"));
        assert_eq!(links[0]["url"], "https://e.com/x");
    }
}
