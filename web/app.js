'use strict';
(() => {
  // ───────────────────────── helpers ─────────────────────────
  const $ = (s, r = document) => r.querySelector(s);
  const $$ = (s, r = document) => Array.from(r.querySelectorAll(s));

  // Element builder. Children: Node | string | number | array; null/false skipped.
  // Text always goes through text nodes; untrusted strings never touch innerHTML.
  function h(tag, a, ...kids) {
    const el = document.createElement(tag);
    if (a) for (const k in a) {
      const v = a[k];
      if (v == null || v === false) continue;
      if (k === 'class') el.className = v;
      else if (k === 'style') el.style.cssText = v;
      else if (k === 'value') el.value = v;
      else if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2), v);
      else el.setAttribute(k, v === true ? '' : String(v));
    }
    add(el, kids);
    return el;
  }
  function add(el, kids) {
    for (const c of kids) {
      if (c == null || c === false) continue;
      if (Array.isArray(c)) add(el, c);
      else el.append(c instanceof Node ? c : String(c));
    }
  }
  function fill(el, ...kids) { el.replaceChildren(); add(el, kids); return el; }

  const json = v => { try { return JSON.stringify(v); } catch { return String(v); } };
  const pretty = v => { if (typeof v === 'string') return v; try { return JSON.stringify(v, null, 2); } catch { return String(v); } };
  const clip = (s, n) => { s = s == null ? '' : String(s); return s.length > n ? s.slice(0, n) + ` … (+${s.length - n} chars)` : s; };
  const nearBottom = el => el.scrollHeight - el.scrollTop - el.clientHeight < 80;
  function coalesce(fn, ms) {
    let t = null;
    return () => { if (t === null) t = setTimeout(() => { t = null; fn(); }, ms); };
  }
  function debounce(fn, ms) { let t; return (...a) => { clearTimeout(t); t = setTimeout(() => fn(...a), ms); }; }

  async function api(path, opts = {}) {
    const init = { method: opts.method || 'GET', headers: {} };
    if (opts.body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(opts.body); }
    const r = await fetch(path, init);
    const t = await r.text();
    let j = null;
    try { j = t ? JSON.parse(t) : null; } catch { /* non-JSON */ }
    if (!r.ok) throw new Error(`${init.method} ${path}: ${(j && (j.error || j.message)) || t || r.status + ' ' + r.statusText}`);
    return j;
  }
  const post = (path, body = {}) => api(path, { method: 'POST', body });
  const patch = (path, body) => api(path, { method: 'PATCH', body });
  function qs(o) {
    const p = new URLSearchParams();
    for (const k in o) if (o[k] !== '' && o[k] != null) p.set(k, o[k]);
    const s = p.toString();
    return s ? '?' + s : '';
  }

  // ── formatting
  function short(s) {
    s = Math.max(0, s);
    if (s < 60) return Math.floor(s) + 's';
    if (s < 3600) return Math.floor(s / 60) + 'm';
    if (s < 86400) return Math.floor(s / 3600) + 'h';
    return Math.floor(s / 86400) + 'd';
  }
  function dur(s) {
    s = Math.max(0, +s || 0);
    if (s < 60) return Math.floor(s) + 's';
    if (s < 3600) return Math.floor(s / 60) + 'm ' + Math.floor(s % 60) + 's';
    if (s < 86400) return Math.floor(s / 3600) + 'h ' + Math.floor(s % 3600 / 60) + 'm';
    return Math.floor(s / 86400) + 'd ' + Math.floor(s % 86400 / 3600) + 'h';
  }
  function rel(ts) {
    if (!ts) return '—';
    const d = (Date.now() - ts) / 1000;
    if (d < -2) return 'in ' + short(-d);
    if (d < 3) return 'now';
    if (d > 7 * 86400) return new Date(ts).toLocaleDateString();
    return short(d) + ' ago';
  }
  const fullTs = ts => ts ? new Date(ts).toLocaleString() : '';
  const tsEl = ts => h('time', { 'data-ts': ts || 0, title: fullTs(ts) }, rel(ts));
  const clk = ts => h('time', { title: fullTs(ts) }, ts ? new Date(ts).toLocaleTimeString() : '');
  function fmtNum(n) {
    n = +n || 0;
    if (n >= 1e9) return (n / 1e9).toFixed(2) + 'B';
    if (n >= 1e6) return (n / 1e6).toFixed(2) + 'M';
    if (n >= 1e4) return (n / 1e3).toFixed(1) + 'k';
    return String(Math.round(n));
  }
  const fmtCost = c => { c = +c || 0; return '$' + c.toFixed(c < 10 ? 4 : 2); };
  function fmtBytes(b) {
    b = +b || 0;
    const u = ['B', 'KB', 'MB', 'GB', 'TB'];
    let i = 0;
    while (b >= 1024 && i < u.length - 1) { b /= 1024; i++; }
    return b.toFixed(i ? 1 : 0) + ' ' + u[i];
  }
  const pctOf = f => Math.round(Math.max(0, Math.min(1, +f || 0)) * 100);
  const meter = (pct, cls) => h('span', { class: 'meter' + (cls ? ' ' + cls : '') }, h('i', { style: `width:${pct}%` }));
  const kv = rows => h('table', { class: 'kv' }, rows.filter(Boolean).map(([k, v]) => h('tr', null, h('th', null, k), h('td', null, v))));

  // Long text block: clamped, click to expand; `open` set remembers expansion across re-renders.
  function clamp(text, open, key) {
    text = clip(text, 100000);
    const long = text.length > 600 || text.split('\n').length > 8;
    const cls = 'mt' + (long ? ' clamp' + (open && open.has(key) ? ' open' : '') : '');
    return h('div', {
      class: cls,
      onclick: long ? e => {
        if (getSelection().toString()) return;
        const on = e.currentTarget.classList.toggle('open');
        if (open) on ? open.add(key) : open.delete(key);
      } : null,
    }, text);
  }
  const capSet = (s, n) => { if (s.size > n) s.delete(s.values().next().value); };

  let toastT;
  function toast(msg, err) {
    const t = $('#toast');
    t.textContent = clip(msg, 300);
    t.className = err ? 'show err' : 'show';
    clearTimeout(toastT);
    toastT = setTimeout(() => { t.className = ''; }, err ? 6000 : 2500);
  }
  const fail = e => toast((e && e.message) || String(e), true);

  // ── shared vocab
  const AGENT_ST = ['idle', 'blocked', 'runnable', 'executing', 'awaiting_model', 'awaiting_tool', 'waiting', 'completed', 'failed', 'cancelled'];
  const TERMINAL = new Set(['completed', 'failed', 'cancelled']);
  const GOAL_ST = ['active', 'pending', 'blocked', 'completed', 'failed', 'cancelled'];
  const FEED_KINDS = ['agent', 'history', 'tool', 'mail', 'memory', 'goal', 'chat', 'approval', 'log'];
  const LIMITS = ['max_active', 'max_agents', 'max_depth', 'max_children', 'max_turns'];

  const names = new Map(); // id → agent name (LRU-capped)
  function noteName(id, name) {
    if (id == null || !name) return;
    names.delete(id);
    names.set(id, name);
    if (names.size > 5000) names.delete(names.keys().next().value);
  }
  function alink(id) {
    if (id == null) return h('span', { class: 'dim' }, '—');
    id = Number(id);
    const n = names.get(id);
    return h('a', {
      class: 'lk', href: '#agents/' + id, title: n || '',
      onclick: e => { e.preventDefault(); e.stopPropagation(); selectAgent(id); },
    }, '#' + id + (n ? ' ' + clip(n, 24) : ''));
  }
  function glink(id) {
    if (id == null) return h('span', { class: 'dim' }, '—');
    id = Number(id);
    const g = G.map.get(id);
    return h('a', {
      class: 'lk', href: '#goals', title: g ? g.title : '',
      onclick: e => { e.preventDefault(); e.stopPropagation(); selectGoal(id); },
    }, 'goal #' + id);
  }

  // ───────────────────────── tabs ─────────────────────────
  const loaders = {}, onShow = {}, loaded = new Set();
  let tab = '';
  function show(t) {
    if (!document.getElementById('p-' + t)) t = 'dash';
    tab = t;
    for (const b of $$('#tabs button')) b.classList.toggle('on', b.dataset.tab === t);
    for (const p of $$('.pane')) p.classList.toggle('on', p.id === 'p-' + t);
    const hash = t === 'agents' && S.id != null ? 'agents/' + S.id : t;
    if (location.hash.slice(1) !== hash) history.replaceState(null, '', '#' + hash);
    if (!loaded.has(t)) { loaded.add(t); if (loaders[t]) loaders[t](); }
    if (onShow[t]) onShow[t]();
  }
  for (const b of $$('#tabs button')) b.addEventListener('click', () => show(b.dataset.tab));

  // ───────────────────────── websocket ─────────────────────────
  const ws = { sock: null, delay: 500, everOpen: false };
  function setConn(state, text) {
    const c = $('#conn');
    c.className = 'conn ' + state;
    c.lastChild.textContent = text;
  }
  const wsOpen = () => ws.sock && ws.sock.readyState === 1;
  function wsSend(o) { if (wsOpen()) ws.sock.send(JSON.stringify(o)); }
  const wsSub = () => wsSend({ subscribe: { agents: S.id != null ? [S.id] : [] } });
  function wsConnect() {
    setConn('connecting', 'connecting…');
    let s;
    try { s = new WebSocket((location.protocol === 'https:' ? 'wss://' : 'ws://') + location.host + '/ws'); }
    catch (e) { wsRetry(); return; }
    ws.sock = s;
    s.onopen = () => {
      ws.delay = 500;
      setConn('live', 'live');
      wsSub();
      if (ws.everOpen) resync();
      ws.everOpen = true;
    };
    s.onmessage = m => {
      let ev;
      try { ev = JSON.parse(m.data); } catch { return; }
      if (Array.isArray(ev)) ev.forEach(onEvent); else if (ev) onEvent(ev);
    };
    s.onclose = () => { if (ws.sock === s) { ws.sock = null; wsRetry(); } };
  }
  function wsRetry() {
    const d = ws.delay + Math.random() * 250;
    setConn('offline', `offline · retry ${Math.ceil(d / 1000)}s`);
    setTimeout(wsConnect, d);
    ws.delay = Math.min(ws.delay * 2, 15000);
  }
  // After a reconnect we may have missed events: refetch what is on screen.
  function resync() {
    api('/api/stats').then(onStats).catch(() => {});
    loadApprovals();
    loaded.clear();
    loaded.add(tab);
    if (loaders[tab]) loaders[tab]();
    alSoft();
    if (S.id != null) {
      adLoad();
      S.stream = ''; S.streamR = false;
      loadHist(false);
      if (S.t !== 'conv') adTab(S.t);
    }
  }

  function onEvent(ev) {
    const d = ev.data;
    switch (ev.kind) {
      case 'stats': onStats(d); return;
      case 'delta': onDelta(ev); return;
      case 'agent': alPatch(d); adOnAgent(d); break;
      case 'history': onHist(ev); break;
      case 'tool': onTool(d); break;
      case 'mail': adOnMail(d); kOnMail(d); break;
      case 'memory': mOnEvent(d); break;
      case 'goal': gOnGoal(d); break;
      case 'chat': cOnChat(d); break;
      case 'approval': cOnApproval(d); break;
    }
    feedPush(ev);
  }

  // ───────────────────────── dashboard ─────────────────────────
  let stats = null;
  const feed = []; // newest first, capped 200
  function onStats(s) {
    if (!s) return;
    stats = s;
    const a = s.agents || {}, sc = s.scheduler || {}, u = s.usage || {};
    $('#hdr-stats').textContent =
      `agents ${a.total ?? 0} · exec ${sc.executing ?? 0}/${sc.max_active ?? 0} · queue ${sc.queue_len ?? 0} · ` +
      `${fmtNum((u.input_tokens || 0) + (u.output_tokens || 0))} tok · ${fmtCost(u.cost_usd)}`;
    if (tab === 'dash') renderDash();
  }
  function renderDash() {
    const s = stats;
    if (!s) return;
    const a = s.agents || {}, g = s.goals || {}, sc = s.scheduler || {}, m = s.models || {}, tiers = m.tiers || {};
    const u = s.usage || {}, p = s.process || {};
    fill($('#d-agents'),
      h('div', { class: 'big' }, a.total ?? 0, h('span', { class: 'dim small' }, ' total')),
      h('div', { class: 'chips' }, AGENT_ST.map(st => h('button', {
        class: 'chip s-' + st, title: `show ${st} agents`, onclick: () => filterAgents(st),
      }, h('i', { class: 'dot' }), st.replace('_', ' '), h('b', null, a[st] ?? 0)))));
    fill($('#d-goals'), kv([
      ['total', g.total ?? 0], ['active', g.active ?? 0], ['completed', g.completed ?? 0], ['failed', g.failed ?? 0],
    ]));
    const ex = sc.executing ?? 0, max = sc.max_active ?? 0;
    fill($('#d-sched'), kv([
      ['executing', [`${ex} / ${max} `, meter(max ? pctOf(ex / max) : 0)]],
      ['queue', sc.queue_len ?? 0],
    ]));
    fill($('#d-proc'), kv([
      ['cpu', [`${(+p.cpu_percent || 0).toFixed(1)}% `, meter(pctOf((+p.cpu_percent || 0) / 100))]],
      ['rss', fmtBytes(p.rss_bytes)], ['threads', p.threads ?? '—'], ['uptime', dur(s.uptime_s)],
    ]));
    fill($('#d-models'), kv([
      ['orchestrator', m.orchestrator || '—'], ['subagent', m.subagent || '—'],
      ['tier low', tiers.low || '—'], ['tier medium', tiers.medium || '—'], ['tier high', tiers.high || '—'],
    ]));
    fill($('#d-usage'), kv([
      ['requests', `${fmtNum(u.requests)} (${u.inflight ?? 0} in flight)`],
      ['input tokens', fmtNum(u.input_tokens)], ['output tokens', fmtNum(u.output_tokens)],
      ['cost', fmtCost(u.cost_usd)],
    ]));
  }
  function feedPush(ev) {
    if (ev.kind === 'stats' || ev.kind === 'delta') return;
    feed.unshift(ev);
    if (feed.length > 200) feed.length = 200;
    if (tab === 'dash') feedSoon();
  }
  function summarize(e) {
    const d = e.data || {};
    switch (e.kind) {
      case 'agent': return `${d.name || ''} ${d.status}${d.activity ? ' · ' + d.activity : ''}`;
      case 'history': return `${d.role}${d.tool_name ? '(' + d.tool_name + ')' : ''}: ${clip(d.text, 200)}`;
      case 'tool': return `${d.name} ${d.status}${d.duration_ms != null ? ' ' + d.duration_ms + 'ms' : ''}${d.is_error ? ' ERROR' : ''}`;
      case 'mail': return `[${d.kind}] ${d.from == null ? 'user' : '#' + d.from} → ${d.to}: ${clip(d.body, 160)}`;
      case 'memory': return `${d.kind}${d.query ? ' "' + clip(d.query, 60) + '"' : ''}${d.entry_id != null ? ' entry #' + d.entry_id : ''}${d.hits != null ? ' hits ' + d.hits : ''}`;
      case 'goal': return `#${d.id} ${clip(d.title, 80)} · ${d.status} ${pctOf(d.progress)}%`;
      case 'chat': return `${d.role}: ${clip(d.text, 200)}`;
      case 'approval': return `${d.resolved ? 'resolved' : 'pending'} #${d.id} ${d.tool}`;
      case 'log': return `[${d.level}] ${clip(d.text, 240)}`;
      default: return clip(json(d), 200);
    }
  }
  function renderFeed() {
    const k = $('#d-feed-kind').value;
    const list = k ? feed.filter(e => e.kind === k) : feed;
    fill($('#d-feed'), list.map(e => h('div', { class: 'row ev k-' + e.kind },
      clk(e.ts), h('span', { class: 'kind' }, e.kind),
      e.agent_id != null ? alink(e.agent_id) : h('span', { class: 'dim' }, '·'),
      h('span', { class: 'sum', title: e.kind === 'log' ? (e.data && e.data.text) || '' : '' }, summarize(e)))));
  }
  const feedSoon = coalesce(renderFeed, 250);
  loaders.dash = () => {
    api('/api/stats').then(onStats).catch(fail);
    api('/api/events?limit=200').then(r => {
      const m = new Map();
      for (const e of [...r.items, ...feed]) if (e.kind !== 'stats' && e.kind !== 'delta') m.set(e.seq, e);
      const all = [...m.values()].sort((a, b) => b.seq - a.seq).slice(0, 200);
      feed.splice(0, feed.length, ...all);
      renderFeed();
    }).catch(fail);
  };
  onShow.dash = () => { renderDash(); renderFeed(); };
  fill($('#d-feed-kind'), h('option', { value: '' }, 'all kinds'), FEED_KINDS.map(k => h('option', { value: k }, k)));
  $('#d-feed-kind').addEventListener('change', renderFeed);

  // ───────────────────────── agent list (virtualised) ─────────────────────────
  const ROW_H = 38, PAGE = 100;
  const AL = { status: '', q: '', parent: '', total: 0, pages: new Map(), byId: new Map(), gen: 0, stale: false };
  const vp = $('#al-vp'), space = $('#al-space');
  const alParams = off => qs({ status: AL.status, q: AL.q, parent: AL.parent, offset: off, limit: PAGE });
  function alIndex(items) { for (const it of items) { AL.byId.set(it.id, it); noteName(it.id, it.name); } }
  function alLoad(p) {
    const g = AL.gen;
    AL.pages.set(p, null);
    api('/api/agents' + alParams(p * PAGE)).then(r => {
      if (g !== AL.gen) return;
      AL.total = r.total;
      AL.pages.set(p, r.items);
      alIndex(r.items);
      alEvict(p);
      alRender();
    }).catch(e => { if (g === AL.gen) AL.pages.delete(p); fail(e); });
  }
  function alEvict(center) {
    if (AL.pages.size <= 12) return;
    for (const [p, items] of AL.pages) {
      if (Math.abs(p - center) <= 5 || !items) continue;
      AL.pages.delete(p);
      for (const it of items) if (AL.byId.get(it.id) === it) AL.byId.delete(it.id);
    }
  }
  function alRange() {
    const top = vp.scrollTop, H = vp.clientHeight || 600;
    return [Math.max(0, Math.floor(top / ROW_H) - 8), Math.min(AL.total, Math.ceil((top + H) / ROW_H) + 8)];
  }
  function alRow(a, i) {
    return h('div', {
      class: 'arow s-' + a.status + (a.id === S.id ? ' sel' : ''), style: `top:${i * ROW_H}px`,
      onclick: () => selectAgent(a.id),
    },
    h('div', { class: 'l1' },
      h('i', { class: 'dot' }), h('b', null, '#' + a.id),
      h('span', { class: 'nm' }, a.name || ''),
      a.role === 'orchestrator' ? h('span', { class: 'tag' }, 'orch') : null,
      a.children ? h('span', { class: 'dim small', title: 'children' }, '⑂' + a.children) : null,
      h('span', { class: 'st' }, a.status), tsEl(a.last_active_at)),
    h('div', { class: 'l2' }, (a.activity ? a.activity + ' — ' : '') + (a.objective || '')));
  }
  function alRender() {
    if (tab !== 'agents') return;
    space.style.height = AL.total * ROW_H + 'px';
    const [s, e] = alRange();
    if (AL.total === 0 && !AL.pages.has(0)) alLoad(0);
    for (let p = Math.floor(s / PAGE); p * PAGE < e; p++) if (!AL.pages.has(p)) alLoad(p);
    const rows = [];
    for (let i = s; i < e; i++) {
      const pg = AL.pages.get(Math.floor(i / PAGE));
      const it = pg && pg[i % PAGE];
      rows.push(it ? alRow(it, i) : h('div', { class: 'arow ph', style: `top:${i * ROW_H}px` }, '…'));
    }
    fill(space, rows);
    $('#al-count').textContent = `${AL.total} agent${AL.total === 1 ? '' : 's'}`;
  }
  // Refetch visible pages in the background, then swap the cache (no flicker).
  function alSoft() {
    if (tab !== 'agents') { AL.stale = true; return; }
    AL.stale = false;
    const [s, e] = alRange();
    const ps = [];
    for (let p = Math.floor(s / PAGE); p * PAGE < Math.max(e, 1); p++) ps.push(p);
    const g = ++AL.gen;
    Promise.all(ps.map(p => api('/api/agents' + alParams(p * PAGE)))).then(rs => {
      if (g !== AL.gen) return;
      AL.pages = new Map();
      AL.byId = new Map();
      rs.forEach((r, k) => { AL.total = r.total; AL.pages.set(ps[k], r.items); alIndex(r.items); });
      alRender();
    }).catch(fail);
  }
  function alReset() {
    AL.gen++;
    AL.pages.clear();
    AL.byId.clear();
    AL.total = 0;
    AL.stale = false;
    vp.scrollTop = 0;
    alRender();
  }
  const alSoftSoon = coalesce(alSoft, 2000);
  const alRenderSoon = coalesce(alRender, 150);
  function alMatch(d) {
    if (AL.status && d.status !== AL.status) return false;
    if (AL.parent !== '' && d.parent !== Number(AL.parent)) return false;
    if (AL.q) return `${d.name || ''} ${d.objective || ''}`.toLowerCase().includes(AL.q.toLowerCase());
    return true;
  }
  function alPatch(d) {
    if (!d || d.id == null) return;
    noteName(d.id, d.name);
    const it = AL.byId.get(d.id);
    if (it) {
      const was = it.status;
      Object.assign(it, d);
      if (AL.status && was !== d.status) alSoftSoon();
      else if (tab === 'agents') alRenderSoon();
    } else if (alMatch(d)) alSoftSoon();
  }
  function setParentFilter(id) {
    AL.parent = id == null ? '' : String(id);
    const c = $('#al-parent');
    c.hidden = id == null;
    c.textContent = id == null ? '' : `children of #${id} ✕`;
  }
  function filterAgents(st) {
    AL.status = st;
    $('#al-status').value = st;
    setParentFilter(null);
    alReset();
    show('agents');
  }
  function listChildren(id) {
    setParentFilter(id);
    alReset();
    show('agents');
  }
  fill($('#al-status'), h('option', { value: '' }, 'all statuses'), AGENT_ST.map(s => h('option', { value: s }, s)));
  $('#al-status').addEventListener('change', e => { AL.status = e.target.value; alReset(); });
  $('#al-q').addEventListener('input', debounce(e => { AL.q = e.target.value.trim(); alReset(); }, 300));
  $('#al-parent').addEventListener('click', () => { setParentFilter(null); alReset(); });
  $('#al-refresh').addEventListener('click', () => alSoft());
  let alRaf = 0;
  vp.addEventListener('scroll', () => {
    if (!alRaf) alRaf = requestAnimationFrame(() => { alRaf = 0; alRender(); });
  });
  window.addEventListener('resize', () => { if (tab === 'agents') alRender(); });
  onShow.agents = () => { if (AL.stale) alSoft(); else alRender(); };

  // ───────────────────────── agent detail ─────────────────────────
  const S = {
    id: null, d: null, gen: 0, t: 'conv',
    hist: [], more: false, histLoaded: false, stream: '', streamNode: null,
    tools: [], openTools: new Set(), mail: [], openMail: new Set(),
  };
  function selectAgent(id) {
    id = Number(id);
    if (S.id !== id) {
      Object.assign(S, {
        id, d: null, gen: S.gen + 1, hist: [], more: false, histLoaded: false, stream: '', streamNode: null,
        tools: [], mail: [],
      });
      S.openTools.clear();
      S.openMail.clear();
      wsSub();
      $('#ad-empty').hidden = true;
      $('#ad-main').hidden = false;
      fill($('#ad-head'), h('div', { class: 'dim' }, `loading #${id}…`));
      fill($('#ad-body'));
      $('#ad-prio').value = '';
      $('#ad-msg').value = '';
      adLoad();
      adTab(S.t);
    }
    if (tab !== 'agents') show('agents');
    else { history.replaceState(null, '', '#agents/' + id); alRender(); }
  }
  function adLoad() {
    const g = S.gen;
    api('/api/agents/' + S.id).then(d => {
      if (g !== S.gen) return;
      S.d = d;
      noteName(d.id, d.name);
      adHead();
      if (document.activeElement !== $('#ad-prio')) $('#ad-prio').value = d.priority;
    }).catch(fail);
  }
  const adLoadSoon = coalesce(() => { if (S.id != null) adLoad(); }, 500);
  function adHead() {
    const d = S.d;
    if (!d) return;
    const u = d.usage || {}, kids = d.children_ids || [];
    fill($('#ad-head'),
      h('div', { class: 'title s-' + d.status },
        h('i', { class: 'dot' }), h('b', null, `#${d.id} ${d.name || ''}`), h('span', { class: 'tag' }, d.role),
        h('span', { class: 'st' }, d.status), d.activity ? h('span', { class: 'dim' }, d.activity) : null),
      kv([
        ['objective', h('div', { class: 'pre' }, d.objective || '')],
        d.criteria ? ['criteria', h('div', { class: 'pre' }, d.criteria)] : null,
        ['parent', alink(d.parent)],
        ['goal', glink(d.goal_id)],
        ['model', `${d.model || '—'} · depth ${d.depth} · priority ${d.priority} · turns ${d.turns}`],
        ['usage', `${fmtNum(u.input_tokens)} in · ${fmtNum(u.output_tokens)} out · ${fmtCost(u.cost_usd)}`],
        ['time', ['created ', tsEl(d.created_at), ' · last active ', tsEl(d.last_active_at)]],
        d.channels && d.channels.length ? ['channels', d.channels.map(c => [h('a', { class: 'lk', onclick: () => commsChannel(c) }, c.startsWith('#') ? c : '#' + c), ' '])] : null,
        ['children', kids.length ? [
          kids.slice(0, 50).map(c => [alink(c), ' ']),
          kids.length > 50 ? h('span', { class: 'dim' }, `+${kids.length - 50} more `) : null,
          h('button', { class: 'mini', onclick: () => listChildren(d.id) }, `list all ${kids.length}`),
        ] : '—'],
        d.result != null ? ['result', h('pre', null, clip(pretty(d.result), 50000))] : null,
        d.error != null ? ['error', h('pre', { class: 'err' }, clip(pretty(d.error), 50000))] : null,
      ]));
  }
  const adHeadSoon = coalesce(adHead, 250);
  function adOnAgent(d) {
    if (!d || S.d == null) return;
    if (d.id === S.id) {
      const was = S.d.status;
      Object.assign(S.d, d);
      adHeadSoon();
      if (TERMINAL.has(d.status) && !TERMINAL.has(was)) adLoadSoon(); // pick up result/error
      if (document.activeElement !== $('#ad-prio')) $('#ad-prio').value = d.priority;
    } else if (d.parent === S.id) {
      const k = S.d.children_ids || (S.d.children_ids = []);
      if (!k.includes(d.id)) { k.push(d.id); adHeadSoon(); }
    }
  }
  function adTab(t) {
    S.t = t;
    for (const b of $$('#ad-tabs button')) b.classList.toggle('on', b.dataset.t === t);
    fill($('#ad-body'), h('div', { class: 'dim pad' }, 'loading…'));
    if (t === 'conv') { if (S.histLoaded) { renderConv(); $('#ad-body').scrollTop = 1e9; } else loadHist(false); }
    else if (t === 'tools') loadTools();
    else loadAgentMail();
  }
  for (const b of $$('#ad-tabs button')) b.addEventListener('click', () => { if (S.id != null) adTab(b.dataset.t); });

  // conversation
  function bubble(m) {
    return h('div', { class: `msg r-${m.role}${m.is_error ? ' err' : ''}` },
      h('div', { class: 'mh' },
        h('b', null, m.role),
        m.tool_name ? h('span', { class: 'tag' }, m.tool_name) : null,
        m.tool_call_id ? h('span', { class: 'dim' }, m.tool_call_id) : null,
        m.is_error ? h('span', { class: 'err' }, 'error') : null,
        h('span', { class: 'dim' }, '#' + m.seq), clk(m.ts)),
      m.text ? clamp(m.text) : null,
      (m.tool_calls || []).map(tc => h('details', { class: 'tc' },
        h('summary', null, '→ ', h('b', null, tc.name), ' ', h('span', { class: 'dim' }, clip(json(tc.args), 160))),
        h('pre', null, clip(pretty(tc.args), 50000)))));
  }
  function streamBubble() {
    S.streamNode = document.createTextNode(S.stream);
    return h('div', { class: 'msg r-assistant streaming', id: 'ad-stream' },
      h('div', { class: 'mh' }, h('b', null, 'assistant'), h('span', { class: 'dim' }, 'streaming…')),
      h('div', { class: 'mt' }, S.streamNode));
  }
  function renderConv() {
    S.streamNode = null;
    fill($('#ad-body'),
      S.more ? h('button', { class: 'older', onclick: () => loadHist(true) }, 'load older')
        : h('div', { class: 'dim small' }, 'start of conversation'),
      S.hist.map(bubble),
      S.stream ? streamBubble() : null);
  }
  function loadHist(older) {
    const g = S.gen, body = $('#ad-body');
    const before = older && S.hist.length ? S.hist[0].seq : undefined;
    api(`/api/agents/${S.id}/history` + qs({ before, limit: 100 })).then(r => {
      if (g !== S.gen) return;
      const m = new Map();
      for (const x of r.items) m.set(x.seq, x);
      for (const x of S.hist) m.set(x.seq, x);
      S.hist = [...m.values()].sort((a, b) => a.seq - b.seq);
      S.more = r.items.length >= 100;
      S.histLoaded = true;
      if (S.t !== 'conv') return;
      if (older) {
        const oh = body.scrollHeight, ot = body.scrollTop;
        renderConv();
        body.scrollTop = ot + body.scrollHeight - oh;
      } else {
        renderConv();
        body.scrollTop = body.scrollHeight;
      }
    }).catch(fail);
  }
  function onDelta(ev) {
    if (ev.agent_id !== S.id || S.id == null) return;
    let t = (ev.data && ev.data.text) || '';
    if (!t) return;
    const r = !!(ev.data && ev.data.reasoning);
    if (r !== !!S.streamR) {
      t = (r ? '[thinking] ' : (S.stream ? '\n\n[answer] ' : '')) + t;
      S.streamR = r;
    }
    S.stream += t;
    if (S.stream.length > 200000) { S.stream = S.stream.slice(-200000); if (S.streamNode) S.streamNode.data = S.stream; }
    if (S.t !== 'conv' || !S.histLoaded) return;
    const body = $('#ad-body'), stick = nearBottom(body);
    if (S.streamNode && S.streamNode.isConnected) S.streamNode.appendData(t);
    else body.append(streamBubble());
    if (stick) body.scrollTop = body.scrollHeight;
  }
  function onHist(ev) {
    const m = ev.data;
    if (!m || ev.agent_id !== S.id || S.id == null) return;
    const last = S.hist[S.hist.length - 1];
    if (last && m.seq <= last.seq) return;
    S.hist.push(m);
    if (S.hist.length > 2000) { S.hist.splice(0, S.hist.length - 2000); S.more = true; }
    if (m.role === 'assistant') { S.stream = ''; S.streamR = false; }
    if (S.t !== 'conv' || !S.histLoaded) return;
    const body = $('#ad-body'), stick = nearBottom(body);
    if (body.childElementCount > 2200) renderConv();
    else {
      const st = $('#ad-stream');
      if (m.role === 'assistant' && st) { st.remove(); S.streamNode = null; }
      const b = bubble(m);
      const st2 = $('#ad-stream');
      if (st2) st2.before(b); else body.append(b);
    }
    if (stick) body.scrollTop = body.scrollHeight;
  }

  // tool runs
  function toolRow(t) {
    return h('details', {
      class: 'tool s-' + t.status + (t.is_error ? ' err' : ''), open: S.openTools.has(t.id),
      ontoggle: e => { if (e.currentTarget.open) { S.openTools.add(t.id); capSet(S.openTools, 200); } else S.openTools.delete(t.id); },
    },
    h('summary', null,
      h('span', { class: 'st' }, t.status), h('b', null, t.name),
      h('span', { class: 'dim' }, clip(json(t.args), 120)),
      t.duration_ms != null ? h('span', { class: 'dim' }, t.duration_ms + 'ms') : null,
      tsEl(t.started_at)),
    h('div', { class: 'dim small' }, `call ${t.call_id} · run #${t.id}`),
    h('pre', null, clip(pretty(t.args), 50000)),
    t.output != null ? h('pre', { class: t.is_error ? 'err' : '' }, clip(pretty(t.output), 100000)) : null);
  }
  function renderTools() {
    fill($('#ad-body'), S.tools.length ? S.tools.map(toolRow) : h('div', { class: 'dim pad' }, 'no tool runs'));
  }
  const toolsSoon = coalesce(() => { if (S.t === 'tools') renderTools(); }, 250);
  function loadTools() {
    const g = S.gen;
    api(`/api/agents/${S.id}/tools?limit=100`).then(r => {
      if (g !== S.gen) return;
      S.tools = r.items;
      if (S.t === 'tools') renderTools();
    }).catch(fail);
  }
  function onTool(d) {
    if (!d || d.agent_id !== S.id || S.id == null) return;
    const i = S.tools.findIndex(x => x.id === d.id);
    if (i >= 0) S.tools[i] = d;
    else { S.tools.unshift(d); if (S.tools.length > 300) S.tools.length = 300; }
    if (S.t === 'tools') toolsSoon();
  }

  // agent mail
  function loadAgentMail() {
    const g = S.gen;
    api('/api/messages' + qs({ agent: S.id, limit: 100 })).then(r => {
      if (g !== S.gen) return;
      S.mail = r.items;
      if (S.t === 'mail') renderAgentMail();
    }).catch(fail);
  }
  function renderAgentMail() {
    fill($('#ad-body'), S.mail.length ? S.mail.map(m => mailRow(m, S.openMail)) : h('div', { class: 'dim pad' }, 'no mail'));
  }
  const agentMailSoon = coalesce(() => { if (S.t === 'mail') renderAgentMail(); }, 250);
  function adOnMail(d) {
    if (!d || S.id == null || !(d.from === S.id || d.to === 'agent:' + S.id)) return;
    const i = S.mail.findIndex(x => x.id === d.id);
    if (i >= 0) S.mail[i] = d;
    else { S.mail.unshift(d); if (S.mail.length > 300) S.mail.length = 300; }
    if (S.t === 'mail') agentMailSoon();
  }

  // actions
  function act(path, method, body) {
    if (S.id == null) return;
    api(`/api/agents/${S.id}${path}`, { method, body }).then(() => toast('ok')).catch(fail);
  }
  $('#ad-int').addEventListener('click', () => act('/interrupt', 'POST', {}));
  $('#ad-term').addEventListener('click', () => {
    if (S.id != null && confirm(`Terminate agent #${S.id}?`)) act('/terminate', 'POST', {});
  });
  function setAgentPrio() {
    const v = parseInt($('#ad-prio').value, 10);
    if (Number.isFinite(v)) act('', 'PATCH', { priority: v }); else toast('priority must be an integer', true);
  }
  $('#ad-prio-set').addEventListener('click', setAgentPrio);
  $('#ad-prio').addEventListener('keydown', e => { if (e.key === 'Enter') setAgentPrio(); });
  function sendAgentMsg() {
    const ta = $('#ad-msg'), text = ta.value.trim();
    if (!text || S.id == null) return;
    post(`/api/agents/${S.id}/message`, { text }).then(() => { ta.value = ''; toast('message sent'); }).catch(fail);
  }
  $('#ad-send').addEventListener('click', sendAgentMsg);
  $('#ad-msg').addEventListener('keydown', e => { if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); sendAgentMsg(); } });

  // ───────────────────────── orchestrator chat / approvals / limits ─────────────────────────
  const C = { items: [], pend: [], appr: new Map(), lim: null };
  // Minimal markdown → DOM. Builds nodes with h(), so model output never touches innerHTML.
  // Supports headings, paragraphs, lists, fenced code, blockquotes, tables, rules, **bold**, *italic*, `code`, [links](http…).
  function mdInline(s) {
    const out = [], re = /(`[^`]+`)|(\*\*\*[^*]+\*\*\*|\*\*[^*]+\*\*|__[^_]+__)|(\*[^*\s][^*]*\*|_[^_\s][^_]*_)|(\[[^\]]+\]\([^)\s]+\))|(https?:\/\/[^\s<>()]+[^\s<>().,;:!?'"])/g;
    let i = 0, m;
    while ((m = re.exec(s))) {
      if (m.index > i) out.push(s.slice(i, m.index));
      const t = m[0];
      if (m[1]) out.push(h('code', null, t.slice(1, -1)));
      else if (m[2]) out.push(t.startsWith('***') ? h('strong', null, h('em', null, mdInline(t.slice(3, -3)))) : h('strong', null, mdInline(t.slice(2, -2))));
      else if (m[3]) out.push(h('em', null, mdInline(t.slice(1, -1))));
      else {
        let label = t, url = t;
        if (m[4]) { const k = t.indexOf(']('); label = t.slice(1, k); url = t.slice(k + 2, -1); }
        out.push(/^https?:\/\//i.test(url) ? h('a', { href: url, target: '_blank', rel: 'noopener noreferrer' }, m[4] ? mdInline(label) : label) : t);
      }
      i = m.index + t.length;
    }
    if (i < s.length) out.push(s.slice(i));
    return out;
  }
  function md(src) {
    const L = String(src || '').replace(/\r\n?/g, '\n').split('\n'), out = [];
    const cells = l => l.trim().replace(/^\||\|$/g, '').split('|').map(c => c.trim());
    const isList = l => /^\s*([-*+]|\d+[.)])\s+/.test(l);
    for (let i = 0; i < L.length;) {
      const l = L[i];
      if (!l.trim()) { i++; continue; }
      let m;
      if ((m = l.match(/^\s*(```|~~~)\s*(\S*)/))) {
        const fence = m[1], buf = [];
        for (i++; i < L.length && !L[i].trim().startsWith(fence); i++) buf.push(L[i]);
        i++;
        out.push(h('pre', null, h('code', null, buf.join('\n'))));
      } else if ((m = l.match(/^\s*(#{1,6})\s+(.*?)\s*#*\s*$/))) {
        out.push(h('h' + Math.min(m[1].length + 1, 6), null, mdInline(m[2]))); i++;
      } else if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(l)) {
        out.push(h('hr')); i++;
      } else if (/^\s*>/.test(l)) {
        const buf = [];
        for (; i < L.length && /^\s*>/.test(L[i]); i++) buf.push(L[i].replace(/^\s*>\s?/, ''));
        out.push(h('blockquote', null, md(buf.join('\n'))));
      } else if (l.includes('|') && i + 1 < L.length && /^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$/.test(L[i + 1])) {
        const head = cells(l); i += 2;
        const rows = [];
        for (; i < L.length && L[i].includes('|') && L[i].trim(); i++) rows.push(cells(L[i]));
        out.push(h('div', { class: 'mdtw' }, h('table', null,
          h('thead', null, h('tr', null, head.map(c => h('th', null, mdInline(c))))),
          h('tbody', null, rows.map(r => h('tr', null, head.map((_, k) => h('td', null, mdInline(r[k] || '')))))))));
      } else if (isList(l)) {
        const ordered = /^\s*\d/.test(l), items = [];
        const base = l.match(/^\s*/)[0].length;
        for (; i < L.length; i++) {
          const x = L[i];
          if (isList(x) && x.match(/^\s*/)[0].length <= base + 1) items.push([x.replace(/^\s*([-*+]|\d+[.)])\s+/, '')]);
          else if (x.trim() && /^\s+/.test(x) && items.length) items[items.length - 1].push(x.replace(/^\s{0,4}/, ''));
          else if (!x.trim() && i + 1 < L.length && /^\s+/.test(L[i + 1]) && items.length) items[items.length - 1].push('');
          else break;
        }
        out.push(h(ordered ? 'ol' : 'ul', null, items.map(it => {
          let k = 1;
          while (k < it.length && it[k].trim() && !isList(it[k]) && !/^\s*(```|~~~|>|#{1,6}\s)/.test(it[k])) k++;
          const first = it.slice(0, k).map(x => x.trim()).join(' '), rest = it.slice(k);
          return h('li', null, mdInline(first), rest.some(r => r.trim()) ? md(rest.join('\n')) : null);
        })));
      } else {
        const buf = [];
        for (; i < L.length && L[i].trim() && !/^\s*(#{1,6}\s|```|~~~|>)/.test(L[i]) && !isList(L[i]); i++) buf.push(L[i].trim());
        if (!buf.length) { buf.push(L[i].trim()); i++; }
        out.push(h('p', null, mdInline(buf.join(' '))));
      }
    }
    return out;
  }

  function chatMsg(m, pend) {
    const rich = m.role === 'orchestrator' && !pend;
    return h('div', { class: `msg r-${m.role}${pend ? ' pend' : ''}` },
      h('div', { class: 'mh' }, h('b', null, m.role), pend ? h('span', { class: 'dim' }, 'sending…') : clk(m.ts)),
      rich ? h('div', { class: 'mt md' }, md(m.text)) : h('div', { class: 'mt' }, m.text || ''));
  }
  function renderChat(bottom) {
    const log = $('#c-log'), stick = bottom || nearBottom(log);
    fill(log,
      C.items.length || C.pend.length ? null : h('div', { class: 'dim pad' }, 'no messages yet'),
      C.items.map(m => chatMsg(m)),
      C.pend.map(text => chatMsg({ role: 'user', text }, true)));
    if (stick) log.scrollTop = log.scrollHeight;
  }
  const chatSoon = coalesce(() => { if (tab === 'chat') renderChat(false); }, 100);
  function loadChat() {
    api('/api/chat?limit=200').then(r => { C.items = r.items; if (tab === 'chat') renderChat(true); }).catch(fail);
  }
  function cOnChat(d) {
    if (!d) return;
    if (d.role === 'user') { const i = C.pend.indexOf(d.text); if (i >= 0) C.pend.splice(i, 1); }
    C.items.push(d);
    if (C.items.length > 500) C.items.splice(0, C.items.length - 500);
    chatSoon();
  }
  function sendChat() {
    const ta = $('#c-text'), text = ta.value.trim();
    if (!text) return;
    ta.value = '';
    C.pend.push(text);
    renderChat(true);
    post('/api/chat', { text }).then(() => {
      // If the echo never arrives over WS, fall back to a reload.
      setTimeout(() => {
        const i = C.pend.indexOf(text);
        if (i >= 0) { C.pend.splice(i, 1); loadChat(); }
      }, 5000);
    }).catch(e => {
      const i = C.pend.indexOf(text);
      if (i >= 0) C.pend.splice(i, 1);
      if (!ta.value) ta.value = text;
      renderChat(false);
      fail(e);
    });
  }
  $('#c-form').addEventListener('submit', e => { e.preventDefault(); sendChat(); });
  $('#c-text').addEventListener('keydown', e => { if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); sendChat(); } });

  function renderAppr() {
    const n = C.appr.size, b = $('#appr-badge');
    b.hidden = !n;
    b.textContent = n;
    $('#c-appr-n').textContent = n;
    const list = [...C.appr.values()].sort((a, z) => a.created_at - z.created_at);
    fill($('#c-appr'), n ? list.map(apprRow) : h('div', { class: 'dim pad' }, 'no pending approvals'));
  }
  function apprRow(a) {
    const go = approve => post('/api/approvals/' + a.id, { approve })
      .then(() => { C.appr.delete(a.id); renderAppr(); toast(approve ? 'approved' : 'rejected'); }).catch(fail);
    return h('div', { class: 'appr' },
      h('div', { class: 'mh' }, h('b', null, a.tool), 'by', alink(a.agent_id), h('span', { class: 'dim' }, '#' + a.id), tsEl(a.created_at)),
      h('pre', null, clip(pretty(a.args), 8000)),
      h('div', { class: 'btns' },
        h('button', { class: 'ok', onclick: () => go(true) }, 'Approve'),
        h('button', { class: 'danger', onclick: () => go(false) }, 'Reject')));
  }
  function loadApprovals() {
    api('/api/approvals').then(r => { C.appr = new Map(r.items.map(a => [a.id, a])); renderAppr(); }).catch(fail);
  }
  function cOnApproval(d) {
    if (!d) return;
    if (d.resolved) C.appr.delete(d.id); else C.appr.set(d.id, d);
    renderAppr();
  }

  fill($('#c-lim'),
    LIMITS.map(k => [h('label', { for: 'lim-' + k, class: 'dim' }, k), h('input', { id: 'lim-' + k, type: 'number', min: '0', step: '1' })]),
    h('span'), h('button', { type: 'submit' }, 'Apply'));
  function fillLimits(l) {
    if (!l) return;
    C.lim = l;
    for (const k of LIMITS) $('#lim-' + k).value = l[k] ?? '';
  }
  function loadLimits() { api('/api/limits').then(fillLimits).catch(fail); }
  $('#c-lim').addEventListener('submit', e => {
    e.preventDefault();
    const body = {};
    for (const k of LIMITS) {
      const v = $('#lim-' + k).value.trim();
      if (v === '') continue;
      const n = parseInt(v, 10);
      if (!Number.isFinite(n)) { toast(`${k} must be an integer`, true); return; }
      if (!C.lim || n !== C.lim[k]) body[k] = n;
    }
    if (!Object.keys(body).length) { toast('no changes'); return; }
    post('/api/limits', body).then(l => { fillLimits(l); toast('limits updated'); }).catch(fail);
  });
  $('#c-lim-reload').addEventListener('click', loadLimits);
  loaders.chat = () => { loadChat(); loadApprovals(); loadLimits(); };
  onShow.chat = () => { renderChat(true); renderAppr(); };

  // ───────────────────────── goals ─────────────────────────
  const G = { map: new Map(), exp: new Set(), sel: null, init: false, dirty: false };
  function loadGoals() {
    api('/api/goals').then(r => {
      G.map = new Map(r.items.map(g => [g.id, g]));
      if (!G.init) {
        G.init = true;
        for (const g of r.items) if (g.parent == null || !G.map.has(g.parent)) G.exp.add(g.id);
      }
      if (G.sel != null) revealGoal(G.sel);
      renderGoals();
      scrollGoal(G.sel);
    }).catch(fail);
  }
  function goalRow(g, depth, nk, open) {
    const pct = pctOf(g.progress);
    return h('div', {
      class: 'grow s-' + g.status + (g.id === G.sel ? ' sel' : ''), 'data-id': g.id,
      style: `padding-left:${6 + depth * 16}px`, onclick: () => selectGoal(g.id),
    },
    h('span', {
      class: 'tg', onclick: e => {
        e.stopPropagation();
        if (!nk) return;
        if (G.exp.has(g.id)) G.exp.delete(g.id); else G.exp.add(g.id);
        renderGoals();
      },
    }, nk ? (open ? '▾' : '▸') : '·'),
    h('i', { class: 'dot' }), h('span', { class: 'dim' }, '#' + g.id),
    h('span', { class: 'gt', title: g.title || '' }, g.title || ''),
    nk ? h('span', { class: 'dim small' }, `(${nk})`) : null,
    h('span', { class: 'st' }, g.status),
    meter(pct), h('span', { class: 'pct' }, pct + '%'),
    alink(g.agent_id),
    g.deps && g.deps.length ? h('span', { class: 'deps' }, 'deps ', g.deps.map(x => [glink(x), ' '])) : null,
    h('input', {
      class: 'prio', type: 'number', step: '1', value: g.priority, title: 'priority (Enter to apply)',
      onclick: e => e.stopPropagation(),
      onchange: e => setGoalPrio(g.id, e.target.value),
      onkeydown: e => { if (e.key === 'Enter') e.target.blur(); },
    }));
  }
  function renderGoals() {
    const tree = $('#g-tree'), ae = document.activeElement;
    if (ae && ae.tagName === 'INPUT' && tree.contains(ae)) { G.dirty = true; return; } // don't clobber an edit
    G.dirty = false;
    const kids = new Map(), roots = [], cnt = {};
    for (const g of G.map.values()) {
      cnt[g.status] = (cnt[g.status] || 0) + 1;
      if (g.parent != null && G.map.has(g.parent)) {
        let a = kids.get(g.parent);
        if (!a) kids.set(g.parent, a = []);
        a.push(g);
      } else roots.push(g);
    }
    const byId = (a, b) => a.id - b.id;
    roots.sort(byId);
    for (const a of kids.values()) a.sort(byId);
    const f = $('#g-filter').value.trim().toLowerCase().replace(/^#/, '');
    const memo = new Map();
    const match = g => {
      if (memo.has(g.id)) return memo.get(g.id);
      memo.set(g.id, false);
      const r = (g.title || '').toLowerCase().includes(f) || String(g.id) === f || (kids.get(g.id) || []).some(match);
      memo.set(g.id, r);
      return r;
    };
    const rows = [], seen = new Set();
    const walk = (g, depth) => {
      if (seen.has(g.id) || (f && !match(g))) return;
      seen.add(g.id);
      const ch = kids.get(g.id) || [];
      const open = f ? true : G.exp.has(g.id);
      rows.push(goalRow(g, depth, ch.length, open));
      if (open) for (const c of ch) walk(c, depth + 1);
    };
    for (const r of roots) walk(r, 0);
    fill(tree, rows.length ? rows : h('div', { class: 'dim pad' }, G.map.size ? 'no matching goals' : 'no goals'));
    $('#g-sum').textContent = `${G.map.size} goals · ` + GOAL_ST.filter(s => cnt[s]).map(s => `${s} ${cnt[s]}`).join(' · ');
    goalDetail();
  }
  const goalsSoon = coalesce(() => { if (tab === 'goals') renderGoals(); }, 300);
  function goalDetail() {
    const p = $('#g-detail'), g = G.map.get(G.sel);
    if (!g) { fill(p, h('div', { class: 'dim' }, G.sel == null ? 'Select a goal' : `goal #${G.sel} not loaded`)); return; }
    const children = [...G.map.values()].filter(x => x.parent === g.id).sort((a, b) => a.id - b.id);
    const pct = pctOf(g.progress);
    fill(p,
      h('div', { class: 'title s-' + g.status }, h('i', { class: 'dot' }), h('b', null, `#${g.id} ${g.title || ''}`), h('span', { class: 'st' }, g.status)),
      kv([
        ['progress', [meter(pct, 'wide'), ` ${pct}%`]],
        ['criteria', h('div', { class: 'pre' }, g.criteria || '—')],
        ['agent', alink(g.agent_id)],
        ['parent', g.parent == null ? '—' : glink(g.parent)],
        ['deps', g.deps && g.deps.length ? g.deps.map(x => {
          const dg = G.map.get(x);
          return h('div', null, glink(x), ' ', dg ? h('span', { class: 'st s-' + dg.status }, dg.status) : null, ' ', dg ? dg.title : '');
        }) : '—'],
        ['children', children.length ? children.map(c => h('div', null, glink(c.id), ' ', h('span', { class: 'st s-' + c.status }, c.status), ' ', c.title)) : '—'],
        ['priority', g.priority],
        ['deadline', g.deadline ? tsEl(g.deadline) : '—'],
        ['retries', g.retries ?? 0],
        ['created', tsEl(g.created_at)],
        g.result != null ? ['result', h('pre', null, clip(pretty(g.result), 50000))] : null,
        g.error != null ? ['error', h('pre', { class: 'err' }, clip(pretty(g.error), 50000))] : null,
      ]));
  }
  function selectGoal(id) {
    id = Number(id);
    G.sel = id;
    revealGoal(id);
    if (tab !== 'goals') show('goals'); else renderGoals();
    scrollGoal(id);
  }
  function revealGoal(id) {
    for (let g = G.map.get(id), n = 0; g && g.parent != null && n < 1000; g = G.map.get(g.parent), n++) G.exp.add(g.parent);
  }
  function scrollGoal(id) {
    const el = id == null ? null : $(`#g-tree [data-id="${Number(id)}"]`);
    if (el) el.scrollIntoView({ block: 'nearest' });
  }
  function setGoalPrio(id, v) {
    const p = parseInt(v, 10);
    if (!Number.isFinite(p)) { toast('priority must be an integer', true); return; }
    patch('/api/goals/' + id, { priority: p }).then(() => {
      const g = G.map.get(id);
      if (g) g.priority = p;
      toast(`goal #${id} priority ${p}`);
    }).catch(fail);
  }
  function gOnGoal(d) {
    if (!d || d.id == null) return;
    G.map.set(d.id, d);
    if (tab === 'goals') goalsSoon(); else G.dirty = true;
  }
  $('#g-tree').addEventListener('focusout', () => setTimeout(() => { if (G.dirty) renderGoals(); }, 0));
  $('#g-filter').addEventListener('input', debounce(renderGoals, 200));
  $('#g-expand').addEventListener('click', () => { for (const id of G.map.keys()) G.exp.add(id); renderGoals(); });
  $('#g-collapse').addEventListener('click', () => { G.exp.clear(); renderGoals(); });
  $('#g-refresh').addEventListener('click', loadGoals);
  loaders.goals = loadGoals;
  onShow.goals = renderGoals;

  // ───────────────────────── memory ─────────────────────────
  const M = { items: [], ev: [], open: new Set() };
  function memSearch() {
    const v = id => $(id).value.trim();
    api('/api/memory/search' + qs({ q: v('#m-q'), kind: v('#m-kind'), tag: v('#m-tag'), agent: v('#m-agent'), limit: 100 }))
      .then(r => { M.items = r.items; M.open.clear(); renderMem(); }).catch(fail);
  }
  function memRow(k) {
    return h('div', { class: 'mem s-' + k.status },
      h('div', { class: 'mh' },
        h('span', { class: 'dim' }, '#' + k.id), h('span', { class: 'tag' }, k.kind), h('b', null, k.title || ''),
        h('span', { class: 'st' }, k.status),
        k.confidence != null ? h('span', { class: 'dim' }, 'conf ' + (+k.confidence).toFixed(2)) : null,
        k.score != null ? h('span', { class: 'dim' }, 'score ' + (+k.score).toFixed(3)) : null),
      clamp(k.content, M.open, k.id),
      h('div', { class: 'prov dim' },
        'by', alink(k.source_agent), '·', glink(k.goal_id), '·', tsEl(k.created_at),
        k.supersedes != null ? `· supersedes #${k.supersedes}` : null,
        (k.tags || []).map(t => h('a', { class: 'chip', title: 'search tag', onclick: () => { $('#m-tag').value = t; memSearch(); } }, '#' + t))));
  }
  function renderMem() {
    $('#m-n').textContent = `${M.items.length} entries`;
    fill($('#m-list'), M.items.length ? M.items.map(memRow) : h('div', { class: 'dim pad' }, 'no entries'));
  }
  function memEvRow(e) {
    return h('div', { class: 'row' },
      tsEl(e.ts), h('span', { class: 'kind' }, e.kind),
      e.agent_id != null ? alink(e.agent_id) : null,
      e.query ? h('a', { class: 'lk', title: 'search this query', onclick: () => { $('#m-q').value = e.query; memSearch(); } }, `"${clip(e.query, 60)}"`) : null,
      e.entry_id != null ? h('span', { class: 'dim' }, 'entry #' + e.entry_id) : null,
      e.hits != null ? h('span', { class: 'dim' }, e.hits + ' hits') : null);
  }
  function renderMemEv() { fill($('#m-ev'), M.ev.length ? M.ev.map(memEvRow) : h('div', { class: 'dim pad' }, 'no events')); }
  const memEvSoon = coalesce(() => { if (tab === 'memory') renderMemEv(); }, 300);
  function loadMemEvents() {
    api('/api/memory/events?limit=200').then(r => {
      const m = new Map();
      for (const e of [...r.items, ...M.ev]) m.set(e.id, e);
      M.ev = [...m.values()].sort((a, b) => b.ts - a.ts || b.id - a.id).slice(0, 300);
      renderMemEv();
    }).catch(fail);
  }
  function mOnEvent(d) {
    if (!d || M.ev.some(x => x.id === d.id)) return;
    M.ev.unshift(d);
    if (M.ev.length > 300) M.ev.length = 300;
    memEvSoon();
  }
  $('#m-form').addEventListener('submit', e => { e.preventDefault(); memSearch(); });
  $('#m-ev-refresh').addEventListener('click', loadMemEvents);
  loaders.memory = () => { memSearch(); loadMemEvents(); };
  onShow.memory = renderMemEv;

  // ───────────────────────── comms ─────────────────────────
  const K = { ch: '', agent: '', items: [], chans: [], more: false, gen: 0, open: new Set() };
  const chanKey = n => (n.startsWith('#') ? n : '#' + n);
  function loadChans() { api('/api/channels').then(r => { K.chans = r.items; renderChans(); }).catch(fail); }
  const chansSoon = coalesce(() => { if (tab === 'comms') loadChans(); }, 5000);
  function renderChans() {
    const ent = (name, label, extra) => h('div', { class: 'chan' + (K.ch === name ? ' sel' : ''), onclick: () => commsChannel(name) },
      h('div', null, h('b', null, label), extra && extra[0]), extra && extra.slice(1));
    fill($('#k-chans'),
      ent('', 'all messages'),
      K.chans.map(c => ent(c.name, chanKey(c.name), [
        h('span', { class: 'dim r' }, c.messages),
        c.topic ? h('div', { class: 'dim small' }, c.topic) : null,
        h('div', { class: 'dim small' }, `${(c.members || []).length} members`),
      ])));
    $('#k-cur').textContent = K.ch ? chanKey(K.ch) : 'all messages';
  }
  function commsChannel(name) {
    const c = K.chans.find(x => chanKey(x.name) === chanKey(name));
    K.ch = c ? c.name : name;
    if (!loaded.has('comms')) { show('comms'); return; }
    if (tab !== 'comms') show('comms');
    renderChans();
    loadMsgs(false);
  }
  function mailRow(m, open) {
    const ag = /^agent:(\d+)$/.exec(m.to || '');
    const to = ag ? alink(+ag[1])
      : m.to && m.to.startsWith('#') ? h('a', { class: 'lk', onclick: () => commsChannel(m.to) }, m.to)
        : h('b', null, m.to);
    return h('div', { class: 'mail' },
      h('div', { class: 'mh' },
        h('span', { class: 'tag' }, m.kind), m.from == null ? h('b', null, 'user') : alink(m.from), '→', to,
        m.status !== 'delivered' ? h('span', { class: 'st s-' + m.status }, m.status) : null,
        m.goal_id != null ? glink(m.goal_id) : null,
        h('span', { class: 'dim' }, '#' + m.id), tsEl(m.ts)),
      clamp(m.body || '', open, m.id));
  }
  function renderMsgs() {
    $('#k-n').textContent = `${K.items.length} messages`;
    fill($('#k-list'),
      K.items.length ? K.items.map(m => mailRow(m, K.open)) : h('div', { class: 'dim pad' }, 'no messages'),
      K.more ? h('button', { class: 'older', onclick: () => loadMsgs(true) }, 'load older') : null);
  }
  const msgsSoon = coalesce(() => { if (tab === 'comms' && !$('#k-pause').checked) renderMsgs(); }, 250);
  function loadMsgs(older) {
    const g = older ? K.gen : ++K.gen;
    const before = older && K.items.length ? K.items[K.items.length - 1].id : undefined;
    api('/api/messages' + qs({ channel: K.ch, agent: K.agent, before, limit: 200 })).then(r => {
      if (g !== K.gen) return;
      if (older) {
        const have = new Set(K.items.map(x => x.id));
        K.items = K.items.concat(r.items.filter(x => !have.has(x.id))).slice(0, 3000);
      } else {
        K.items = r.items;
        K.open.clear();
      }
      K.more = r.items.length >= 200;
      renderMsgs();
    }).catch(fail);
  }
  function kMatch(d) {
    if (K.ch && d.to !== chanKey(K.ch)) return false;
    if (K.agent !== '') {
      const a = Number(K.agent);
      if (d.from !== a && d.to !== 'agent:' + a) return false;
    }
    return true;
  }
  function kOnMail(d) {
    if (!d) return;
    if (d.to && d.to.startsWith('#')) chansSoon();
    if (!kMatch(d)) return;
    const i = K.items.findIndex(x => x.id === d.id);
    if (i >= 0) K.items[i] = d;
    else { K.items.unshift(d); if (K.items.length > 1000) { K.items.length = 1000; K.more = true; } }
    msgsSoon();
  }
  $('#k-agent').addEventListener('input', debounce(e => { K.agent = e.target.value.trim(); loadMsgs(false); }, 400));
  $('#k-pause').addEventListener('change', e => { if (!e.target.checked) renderMsgs(); });
  $('#k-chan-refresh').addEventListener('click', loadChans);
  loaders.comms = () => { loadChans(); loadMsgs(false); };
  onShow.comms = () => { renderChans(); renderMsgs(); };

  // ───────────────────────── restart & resume ─────────────────────────
  // The server drains running turns, saves state, re-execs, and resumes agents; this watches /api/stats
  // through the gap and reloads once a fresh process answers.
  const sleepMs = ms => new Promise(r => setTimeout(r, ms));
  function restartPhase(title, detail = '') {
    $('#restart-phase').textContent = title;
    $('#restart-detail').textContent = detail;
  }
  async function restartAndResume() {
    const running = ((stats || {}).scheduler || {}).executing ?? 0;
    if (!confirm(`Restart Gondon and resume every agent?\n\n${running} running turn(s) get up to 2 minutes to finish first; anything still running after that resumes on the new process.`)) return;
    try { await post('/api/restart', { drain_s: 120 }); } catch (e) { fail(e); return; }
    $('#restart-overlay').hidden = false;
    const t0 = Date.now();
    let sawDown = false;
    for (;;) {
      await sleepMs(1000);
      const secs = Math.round((Date.now() - t0) / 1000);
      let s = null;
      try { s = await api('/api/stats'); } catch { sawDown = true; }
      if (s && s.restarting) {
        restartPhase('Draining running turns…', `${(s.scheduler || {}).executing ?? 0} still running · ${secs}s`);
      } else if (!s) {
        restartPhase('Restarting process…', `${secs}s`);
      } else if (sawDown || s.uptime_s * 1000 < Date.now() - t0) {
        restartPhase('Resumed', `${(s.agents || {}).total ?? 0} agents back · reloading`);
        await sleepMs(600);
        location.reload();
        return;
      } else {
        // Still the old process and no longer restarting: the re-exec failed and it carried on in place.
        $('#restart-overlay').hidden = true;
        fail(new Error('Restart failed; the server kept running. Check its log.'));
        return;
      }
      if (secs > 900) { restartPhase('This is taking too long', 'Check the server log, then reload this page.'); return; }
    }
  }
  $('#restart-btn').addEventListener('click', restartAndResume);

  // ───────────────────────── files (workspace explorer) ─────────────────────────
  const F = { items: [], open: new Set(), sel: null, file: null, raw: false, sig: '', side: true };
  try { F.open = new Set(JSON.parse(localStorage.getItem('gondon.f.open') || '[]')); } catch { /* storage off */ }
  try { F.side = localStorage.getItem('gondon.f.side') !== '0'; } catch { /* storage off */ }
  const fSave = () => { try { localStorage.setItem('gondon.f.open', JSON.stringify([...F.open])); } catch { /* storage off */ } };
  const isMd = p => /\.(md|markdown)$/i.test(p);

  function fTree() {
    const root = { name: '', path: '', dir: true, kids: new Map() };
    for (const it of F.items) {
      const parts = it.path.split('/');
      let n = root;
      parts.forEach((part, i) => {
        const p = parts.slice(0, i + 1).join('/');
        if (!n.kids.has(part)) n.kids.set(part, { name: part, path: p, dir: i < parts.length - 1, kids: new Map() });
        n = n.kids.get(part);
      });
      Object.assign(n, { dir: it.dir, size: it.size, mtime: it.mtime });
    }
    return root;
  }
  const fSorted = n => [...n.kids.values()].sort((a, b) => (b.dir - a.dir) || a.name.localeCompare(b.name, undefined, { numeric: true }));
  function fMatches(n, q) {
    if (!q) return true;
    if (n.path.toLowerCase().includes(q)) return true;
    return n.dir && [...n.kids.values()].some(k => fMatches(k, q));
  }
  function fRows(n, depth, q, out) {
    for (const k of fSorted(n)) {
      if (!fMatches(k, q)) continue;
      const open = q ? true : F.open.has(k.path);
      out.push(h('div', {
        class: 'frow' + (k.dir ? ' fdir' : '') + (F.sel === k.path ? ' on' : ''),
        style: `padding-left:${8 + depth * 14}px`, title: k.path,
        onclick: () => {
          if (k.dir) { F.open.has(k.path) ? F.open.delete(k.path) : F.open.add(k.path); fSave(); fRender(); }
          else fOpen(k.path);
        },
      },
        h('span', { class: 'fcar' }, k.dir ? (open ? '▾' : '▸') : ''),
        h('span', { class: 'fico' }, k.dir ? (open ? '📂' : '📁') : (isMd(k.path) ? '📝' : '📄')),
        h('span', { class: 'fname' }, k.name),
        k.dir ? null : h('span', { class: 'dim fsz' }, fmtBytes(k.size))));
      if (k.dir && open) fRows(k, depth + 1, q, out);
    }
    return out;
  }
  function fRender() {
    const q = $('#f-filter').value.trim().toLowerCase();
    const rows = fRows(fTree(), 0, q, []);
    fill($('#f-tree'), rows.length ? rows : h('div', { class: 'empty dim' }, F.items.length ? 'no matches' : 'workspace is empty'));
    const files = F.items.filter(i => !i.dir);
    $('#f-sum').textContent = `${files.length} files · ${fmtBytes(files.reduce((s, i) => s + i.size, 0))}` + (F.trunc ? ' · list truncated' : '');
  }
  function fLayout() {
    $('#f-side').hidden = !F.side;
    $('#f-toggle').classList.toggle('on', F.side);
  }
  function loadFiles() {
    return api('/api/files').then(r => {
      const items = r.items || [];
      const sig = items.map(i => `${i.path}|${i.size}|${i.mtime}`).sort().join('\n');
      F.trunc = r.truncated;
      if (sig !== F.sig) {
        F.sig = sig; F.items = items;
        if (tab === 'files') fRender();
        // Reload the open file if an agent changed it.
        const cur = F.file && items.find(i => i.path === F.file.path);
        if (cur && cur.mtime !== F.file.mtime) fOpen(F.file.path, true);
      }
    }).catch(fail);
  }
  function fOpen(path, quiet) {
    F.sel = path;
    if (!quiet) { F.raw = false; fRender(); fill($('#f-view'), h('div', { class: 'empty dim' }, 'loading…')); }
    api('/api/files/read' + qs({ path })).then(f => { if (F.sel === path) { F.file = f; fShow(); } }).catch(fail);
  }
  function fShow() {
    const f = F.file, v = $('#f-view');
    $('#f-path').textContent = f.path;
    $('#f-meta').textContent = `${fmtBytes(f.size)} · modified ${new Date(f.mtime).toLocaleString()}`;
    const doc = isMd(f.path) && !f.binary;
    $('#f-raw').hidden = !doc;
    $('#f-raw').textContent = F.raw ? 'rendered' : 'raw';
    const top = v.scrollTop;
    fill(v,
      f.truncated ? h('div', { class: 'dim pad' }, 'showing the first 2 MB only') : null,
      f.binary ? h('div', { class: 'empty dim' }, 'binary file, not shown')
        : doc && !F.raw ? h('div', { class: 'mt md fdoc' }, md(f.text))
        : h('pre', { class: 'fpre' }, f.text));
    v.scrollTop = top;
  }
  $('#f-filter').addEventListener('input', debounce(fRender, 120));
  $('#f-refresh').addEventListener('click', loadFiles);
  $('#f-expand').addEventListener('click', () => { for (const i of F.items) if (i.dir) F.open.add(i.path); fSave(); fRender(); });
  $('#f-collapse').addEventListener('click', () => { F.open.clear(); fSave(); fRender(); });
  $('#f-raw').addEventListener('click', () => { F.raw = !F.raw; if (F.file) fShow(); });
  $('#f-toggle').addEventListener('click', () => {
    F.side = !F.side; fLayout();
    try { localStorage.setItem('gondon.f.side', F.side ? '1' : '0'); } catch { /* storage off */ }
  });
  fLayout();
  setInterval(() => { if (tab === 'files' && !document.hidden) loadFiles(); }, 4000);
  loaders.files = loadFiles;
  onShow.files = () => { fRender(); loadFiles(); };

  // ───────────────────────── boot ─────────────────────────
  setInterval(() => {
    for (const e of $$('.pane.on time[data-ts]')) { const ts = +e.dataset.ts; if (ts) e.textContent = rel(ts); }
  }, 10000);
  api('/api/stats').then(onStats).catch(fail);
  loadApprovals();
  wsConnect();
  const [t0, id0] = location.hash.slice(1).split('/');
  if (t0 === 'agents' && id0 && Number.isFinite(+id0)) selectAgent(+id0);
  else show(t0 || 'dash');
})();
