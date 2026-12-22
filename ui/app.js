"use strict";
const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => [...r.querySelectorAll(s)];
const esc = (s) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const icon = (n) => `<svg class="i" aria-hidden="true"><use href="#i-${n}"/></svg>`;
const store = {
  get(k) { try { return localStorage.getItem(k) || ""; } catch { return ""; } },
  set(k, v) { try { v ? localStorage.setItem(k, v) : localStorage.removeItem(k); } catch { /* private mode */ } },
};

/* ---------- Formatting ---------- */
const nf = new Intl.NumberFormat();
const compact = new Intl.NumberFormat(undefined, { notation: "compact", maximumFractionDigits: 1 });
const clock = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const day = new Intl.DateTimeFormat(undefined, { weekday: "short", month: "short", day: "numeric" });
const full = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "medium" });
let skew = 0; // server clock minus browser clock
const now = () => Date.now() + skew;
const n = (v, one, many = one + "s") => `${nf.format(v)} ${v === 1 ? one : many}`;
function dur(ms) {
  if (ms < 1000) return `${Math.max(0, Math.round(ms))}ms`;
  const s = ms / 1000;
  if (s < 10) return `${s.toFixed(1)}s`;
  if (s < 60) return `${Math.round(s)}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${Math.round(s % 60)}s`.replace(" 60s", " 59s");
  const h = Math.floor(m / 60);
  return h < 48 ? `${h}h ${m % 60}m` : `${Math.round(h / 24)} days`;
}
function ago(ts) {
  const s = Math.max(0, (now() - ts) / 1000);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return `${n(Math.floor(s / 86400), "day")} ago`;
}
const isLive = (s) => now() - s.last_event_at < 180000;
const agentName = (a) => ({ opencode: "OpenCode", jcode: "jcode", dsh: "DSH" })[a] || a.charAt(0).toUpperCase() + a.slice(1);
const titleOf = (s) => s.title || (s.source === "guardian_review" ? "Approval review" : s.parent ? "Subagent" : "Untitled session");
const link = (id, seq) => `#/session/${encodeURIComponent(id)}${seq ? `?seq=${seq}` : ""}`;
const short = (tool) => tool.replace(/^mcp__(.+)__/, "");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function toast(text) {
  const t = $("#toast");
  t.textContent = text;
  t.classList.add("on");
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => t.classList.remove("on"), 1800);
}
async function copy(text, what) {
  try {
    await navigator.clipboard.writeText(text);
  } catch {
    // Plain HTTP on the tailnet has no clipboard API.
    const a = document.createElement("textarea");
    a.value = text;
    a.style.cssText = "position:fixed;opacity:0";
    document.body.append(a);
    a.select();
    document.execCommand("copy");
    a.remove();
  }
  toast(`${what} copied`);
}

/* ---------- Markdown: escape first, then format ---------- */
function inline(s) {
  const codes = [];
  let h = esc(s).replace(/(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)/g, (_, _t, c) => `\u0000${codes.push(c) - 1}\u0000`);
  h = h
    .replace(/\[([^\]\n]+)\]\((https?:\/\/[^\s)]+)\)/g, '<a href="$2" target="_blank" rel="noreferrer">$1</a>')
    .replace(/\[([^\]\n]+)\]\(((?:file:|[/~.])[^\s)]*)\)/g, '<span title="$2">$1</span>')
    .replace(/(^|[\s(])(https?:\/\/[^\s<)]+[^\s<).,;:!?])/g, '$1<a href="$2" target="_blank" rel="noreferrer">$2</a>')
    .replace(/\*\*([^*\n]+)\*\*/g, "<strong>$1</strong>")
    .replace(/(^|[\s(])\*([^*\s][^*\n]*)\*(?=[\s).,;:!?]|$)/g, "$1<em>$2</em>");
  return h.replace(/\u0000(\d+)\u0000/g, (_, i) => `<code>${codes[i]}</code>`);
}
function markdown(src) {
  const lines = src.replace(/\r/g, "").replace(/\u0000/g, "").split("\n");
  const out = [];
  const isList = (l) => /^\s*([-*+]|\d+[.)])\s+/.test(l);
  const starts = (l) => /^\s*(```|~~~|#{1,6}\s|>)/.test(l) || isList(l);
  let i = 0;
  while (i < lines.length) {
    const l = lines[i];
    const fence = l.match(/^\s*(```+|~~~+)/);
    if (fence) {
      const body = [];
      i++;
      while (i < lines.length && !lines[i].trim().startsWith(fence[1])) body.push(lines[i++]);
      i++;
      out.push(`<pre><code>${esc(body.join("\n"))}</code></pre>`);
    } else if (!l.trim()) {
      i++;
    } else if (/^#{1,6}\s/.test(l)) {
      out.push(`<h3>${inline(l.replace(/^#+\s+/, ""))}</h3>`);
      i++;
    } else if (/^\s*>/.test(l)) {
      const body = [];
      while (i < lines.length && /^\s*>/.test(lines[i])) body.push(lines[i++].replace(/^\s*>\s?/, ""));
      out.push(`<blockquote>${body.map(inline).join("<br>")}</blockquote>`);
    } else if (l.includes("|") && /^\s*\|?\s*:?-{2,}[-|:\s]*$/.test(lines[i + 1] || "")) {
      const cells = (r) => r.trim().replace(/^\||\|$/g, "").split("|").map((c) => inline(c.trim()));
      let t = `<div class="scroll"><table><thead><tr>${cells(l).map((c) => `<th>${c}</th>`).join("")}</tr></thead><tbody>`;
      i += 2;
      while (i < lines.length && lines[i].includes("|")) t += `<tr>${cells(lines[i++]).map((c) => `<td>${c}</td>`).join("")}</tr>`;
      out.push(`${t}</tbody></table></div>`);
    } else if (isList(l)) {
      // Nesting follows indentation.
      const root = { kids: [] };
      const stack = [{ indent: -1, node: root }];
      while (i < lines.length && (isList(lines[i]) || (lines[i].trim() && /^\s{2,}/.test(lines[i])))) {
        const m = lines[i].match(/^(\s*)([-*+]|\d+[.)])\s+(.*)$/);
        if (m) {
          while (stack.length > 1 && stack.at(-1).indent >= m[1].length) stack.pop();
          const node = { text: m[3], ordered: /\d/.test(m[2]), start: parseInt(m[2], 10), kids: [] };
          stack.at(-1).node.kids.push(node);
          stack.push({ indent: m[1].length, node });
        } else {
          stack.at(-1).node.text += ` ${lines[i].trim()}`;
        }
        i++;
      }
      const list = (kids) => {
        const tag = kids[0].ordered ? "ol" : "ul";
        const from = kids[0].ordered && kids[0].start !== 1 ? ` start="${kids[0].start}"` : "";
        return `<${tag}${from}>${kids.map((k) => `<li>${inline(k.text)}${k.kids.length ? list(k.kids) : ""}</li>`).join("")}</${tag}>`;
      };
      out.push(list(root.kids));
    } else {
      const body = [l];
      i++;
      while (i < lines.length && lines[i].trim() && !starts(lines[i])) body.push(lines[i++]);
      out.push(`<p>${body.map(inline).join("<br>")}</p>`);
    }
  }
  return out.join("");
}

/* ---------- API ---------- */
let token = store.get("bm_token");
async function tailnetToken() {
  try {
    const r = await fetch("/ui/token");
    if (r.ok) token = (await r.json()).token || "";
    store.set("bm_token", token);
  } catch { /* shown by the login form */ }
  return Boolean(token);
}
async function request(path, init = {}, retry = true) {
  const r = await fetch(path, { ...init, headers: { ...init.headers, Authorization: `Bearer ${token}` } });
  if (r.status === 401) {
    token = "";
    if (retry && (await tailnetToken())) return request(path, init, false);
    store.set("bm_token", "");
    login("That token was rejected. Paste the current one.");
    throw new Error("Not signed in");
  }
  const body = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(body.error || `The server answered ${r.status}`);
  if (body.now) skew = body.now - Date.now();
  return body;
}
const get = (path, params = {}, signal) => {
  const q = new URLSearchParams(Object.entries(params).filter(([, v]) => v !== "" && v != null));
  return request(`/v1/ui/${path}?${q}`, { signal });
};
const readEvent = async (id, seq) => {
  const r = await request("/v1/tools/sessions_read", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ session_id: id, from_seq: seq, to_seq: seq, limit: 1, max_chars: 256000 }),
  });
  return { text: r.events[0]?.content || "", cut: r.truncated };
};

function login(message = "") {
  $("#app").innerHTML = `<form class="login"><h1>Agent Lake</h1>
    <p class="faint">Paste the token from <span class="mono">~/.config/bitter-memory/config.toml</span>. Browsers on the tailnet sign in by themselves.</p>
    <input type="password" name="t" aria-label="Token" placeholder="Token" autocomplete="off" required autofocus>
    ${message ? `<p class="bad" role="alert">${esc(message)}</p>` : ""}<button class="btn">Sign in</button></form>`;
  $(".login").onsubmit = (e) => {
    e.preventDefault();
    token = e.target.t.value.trim();
    store.set("bm_token", token);
    start();
  };
}

/* ---------- Frame ---------- */
let route = {};
let current = null; // the open session's view

function frame() {
  $("#app").innerHTML = `<header class="top"><a class="brand" href="#/">${icon("lake")}<span>Agent Lake</span></a>
    <button class="finder" id="finder">${icon("search")}<span>Search prompts, replies and commands</span><kbd>/</kbd></button>
    <nav><a href="#/" data-nav="">Sessions</a><a href="#/usage" data-nav="usage">Usage</a></nav>
    <button class="btn icon" id="theme" title="Switch theme" aria-label="Switch theme">${icon("theme")}</button></header>
    <main></main>`;
  $("#finder").onclick = () => palette();
  $("#theme").onclick = () => {
    const dark = getComputedStyle(document.documentElement).colorScheme === "dark" || (!document.documentElement.dataset.theme && matchMedia("(prefers-color-scheme: dark)").matches);
    document.documentElement.dataset.theme = dark ? "light" : "dark";
    store.set("bm_theme", document.documentElement.dataset.theme);
  };
}
const loading = (rows) => `<div class="page" aria-busy="true">${'<div class="sk"></div>'.repeat(rows)}</div>`;
function failure(e, retry) {
  $("main").innerHTML = `<div class="page"><p class="empty">This did not load. ${esc(e.message)}.<br><button class="btn">Try again</button></p></div>`;
  $("main .btn").onclick = retry;
}
/* Replace markup without losing the keyboard focus inside it. */
function redraw(el, html) {
  if (el.last === html) return;
  const f = el.contains(document.activeElement) ? document.activeElement : null;
  const key = f && ["href", "data-key"].map((a) => [a, f.getAttribute(a)]).find(([, v]) => v);
  el.innerHTML = el.last = html;
  if (key) $(`[${key[0]}="${CSS.escape(key[1])}"]`, el)?.focus({ preventScroll: true });
}

/* ---------- Sessions ---------- */
const SHORT = 2 * 60000;
const list = { rows: [], next: null, agent: "", host: "", project: "", sources: [], open: new Set(), y: 0 };

function home() {
  $("main").innerHTML = `<div class="page"><div class="head"><h1>Sessions</h1>
      <div class="filters"><select id="fAgent" aria-label="Agent"></select><select id="fHost" aria-label="Machine"></select><button class="btn" id="fProject" hidden></button></div></div>
    <div id="list"></div></div>`;
  $("#fAgent").onchange = (e) => filter({ agent: e.target.value });
  $("#fHost").onchange = (e) => filter({ host: e.target.value });
  $("#fProject").onclick = () => filter({ project: "" });
  $("#list").onclick = (e) => {
    const p = e.target.closest("[data-project]");
    if (p) return filter({ project: p.dataset.project });
    const b = e.target.closest("[data-day]");
    if (!b) return;
    if (!list.open.delete(b.dataset.day)) list.open.add(b.dataset.day);
    drawList();
  };
  drawFilters();
  if (list.rows.length) {
    drawList();
    scrollTo(0, list.y);
  } else $("#list").innerHTML = '<div class="sk"></div>'.repeat(12);
  loadList();
  if (!list.sources.length) get("usage", { hours: 1 }).then((u) => { list.sources = u.sources; drawFilters(); }, () => {});
}
function filter(change) {
  Object.assign(list, change, { rows: [], next: null });
  drawFilters();
  scrollTo(0, 0);
  loadList();
}
function drawFilters() {
  if (!$("#fAgent")) return;
  const options = (key, all, name) => {
    const values = [...new Set(list.sources.map((s) => s[key]))].sort();
    return `<option value="">${all}</option>${values.map((v) => `<option value="${esc(v)}"${v === list[key] ? " selected" : ""}>${esc(name(v))}</option>`).join("")}`;
  };
  $("#fAgent").innerHTML = options("agent", "All agents", agentName);
  $("#fHost").innerHTML = options("host", "All machines", String);
  $("#fProject").hidden = !list.project;
  $("#fProject").innerHTML = `<span class="clip">Only ${esc(list.project)}</span>${icon("close")}`;
}
async function loadList(append = false) {
  const asked = `${list.agent}|${list.host}|${list.project}`;
  list.busy = true;
  let loaded = false;
  try {
    const limit = append ? 100 : Math.min(200, Math.max(100, list.next || 0));
    const r = await get("sessions", { agent: list.agent, host: list.host, project: list.project, offset: append ? list.next : 0, limit });
    if (asked !== `${list.agent}|${list.host}|${list.project}`) return;
    const fresh = new Set(r.sessions.map((s) => s.session_id));
    const rest = list.rows.filter((s) => !fresh.has(s.session_id));
    if (append) list.rows = [...rest, ...r.sessions];
    else list.rows = [...r.sessions, ...(list.next > limit ? rest : [])];
    if (append || !(list.next > limit)) list.next = r.next;
    drawList();
    loaded = true;
  } catch (e) {
    if (!list.rows.length && $("#list")) $("#list").innerHTML = `<p class="empty">Sessions did not load. ${esc(e.message)}.</p>`;
  } finally {
    list.busy = false;
    // Only a page that loaded asks for the next one, so a failure does not loop.
    if (loaded) more();
  }
}
function more() {
  if ($("#list") && list.next && !list.busy && scrollY + innerHeight > document.documentElement.scrollHeight - 900) loadList(true);
}
function rowHtml(s) {
  const live = isLive(s);
  return `<div class="row"><a class="t clip" href="${link(s.session_id)}" title="${esc(titleOf(s))}">${esc(titleOf(s))}</a>
    <span class="p clip">${s.project ? `<button data-project="${esc(s.project)}" data-key="p${esc(s.session_id)}" title="Show only ${esc(s.project)}">${esc(s.project)}</button>` : ""}</span>
    <span class="a clip">${esc(agentName(s.agent))} on ${esc(s.host)}</span>
    <time title="${full.format(s.last_event_at)}">${live ? '<span class="live"></span>Working' : clock.format(s.last_event_at)}</time></div>`;
}
function drawList() {
  const el = $("#list");
  if (!el) return;
  const groups = [];
  const live = list.rows.filter(isLive);
  if (live.length) groups.push({ name: "Working now", rows: live, short: [] });
  const today = day.format(now());
  const yesterday = day.format(now() - 86400000);
  let last = "";
  for (const s of list.rows) {
    if (isLive(s)) continue;
    const d = day.format(s.last_event_at);
    if (d !== last) groups.push({ name: d === today ? "Today" : d === yesterday ? "Yesterday" : d, day: d, rows: [], short: [] });
    last = d;
    // Tests, health checks and app-generated requests end within seconds.
    groups.at(-1)[s.last_event_at - s.started_at < SHORT ? "short" : "rows"].push(s);
  }
  redraw(el, groups.map((g) => {
    const open = list.open.has(g.day);
    return `<section><h2>${g.name}</h2>${g.rows.map(rowHtml).join("")}${g.short.length ? `<button class="fold" data-day="${esc(g.day)}" data-key="${esc(g.day)}" aria-expanded="${open}">${icon("chevron")}${n(g.short.length, "run")} under 2 minutes</button>${open ? g.short.map(rowHtml).join("") : ""}` : ""}</section>`;
  }).join("") || '<p class="empty">No sessions match these filters.</p>');
}

/* ---------- Usage ---------- */
let hours = 24;
async function usage() {
  const want = hours;
  if (!$(".usage")) $("main").innerHTML = loading(10);
  let u;
  try {
    u = await get("usage", { hours: want });
  } catch (e) {
    if (route.page === "usage") failure(e, usage);
    return;
  }
  if (route.page !== "usage" || want !== hours) return;
  list.sources = u.sources;
  const machines = [...new Set(u.sources.map((s) => s.host))].map((h) => u.sources.filter((s) => s.host === h)).sort((a, b) => Math.max(...b.map((s) => s.latest)) - Math.max(...a.map((s) => s.latest)));
  $("main").innerHTML = `<div class="page usage"><div class="head"><h1>Usage</h1><div class="seg" role="group" aria-label="Time range">
      ${[[6, "6 hours"], [24, "24 hours"], [168, "7 days"]].map(([h, l]) => `<button data-h="${h}" aria-pressed="${h === hours}">${l}</button>`).join("")}</div></div>
    <h2>Tokens by model</h2>${u.usage.length ? `<div class="scroll"><table><thead><tr><th>Model</th><th>Agent</th><th class="r">Output</th><th class="r">New input</th><th class="r">Cached input</th><th class="r">Cost</th></tr></thead><tbody>
      ${u.usage.map((m) => `<tr><td>${m.model ? esc(m.model) : '<span class="faint">Model not reported</span>'}</td><td>${esc(agentName(m.agent))}</td>
        ${[m.output, m.input, m.cache_read].map((v) => `<td class="r" title="${nf.format(v || 0)}">${v == null ? "" : compact.format(v)}</td>`).join("")}
        <td class="r">${m.priced ? `$${m.cost.toFixed(2)}` : '<span class="faint">Not reported</span>'}</td></tr>`).join("")}</tbody></table></div>` : '<p class="empty">No agent reported token use in this window.</p>'}
    <h2>Last saved activity</h2><div class="scroll"><table><thead><tr><th>Machine</th><th>Agent</th><th class="r">Sessions</th><th class="r">Last activity</th></tr></thead><tbody>
      ${machines.map((rows) => rows.map((s, i) => `<tr${i < rows.length - 1 ? ' class="same"' : ""}><td>${i ? "" : esc(s.host)}</td><td>${esc(agentName(s.agent))}</td><td class="r">${nf.format(s.sessions)}</td><td class="r" title="${full.format(s.latest)}">${ago(s.latest)}</td></tr>`).join("")).join("")}</tbody></table></div></div>`;
  $$("[data-h]").forEach((b) => { b.onclick = () => { hours = Number(b.dataset.h); $$("[data-h]").forEach((x) => x.setAttribute("aria-pressed", x === b)); $(".usage").setAttribute("aria-busy", "true"); usage(); }; });
}

/* ---------- Session model ---------- */
const ASKS = /^(AskUserQuestion|request_user_input|ask_user|question)$/;
const SPAWNS = /^(Agent|Task|spawn_agent|task)$/;
const IDLE = 15 * 60000;
/* Harness records that explain why an agent carried on. The rest repeat what
   the page already shows, so they stay out of it. */
const NOTES = /^(Background task finished|Message from another agent|Hook message|Turn interrupted|Context summarized|Output without a saved call)$/;

/* A session reads as turns: a prompt, the work it caused, and the replies. */
function analyse(d, asked) {
  const live = isLive(d.session);
  const items = d.items.filter((i) => i.kind !== "note" || NOTES.test(i.label) || asked.has(i.seq));
  for (const i of items) delete i.child;
  const turns = [];
  const lastTool = items.findLast((i) => i.kind === "tool");
  let end = items[0]?.ts ?? 0;
  for (const it of items) {
    const gap = it.ts - end;
    // Time before a prompt or a notice is waiting, not work.
    it.spent = gap > 0 && gap <= IDLE && it.kind !== "user" && it.kind !== "note" ? gap : 0;
    end = Math.max(end, it.ts);
    if (it.kind === "tool") {
      it.running = !it.end && !it.result && live && it === lastTool;
      const stop = it.end ?? (it.running ? now() : it.ts);
      it.took = it.end || it.running ? stop - it.ts : null;
      if (!ASKS.test(it.label)) it.spent += Math.max(0, stop - end);
      end = Math.max(end, stop);
    }
    if (it.kind === "user" || !turns.length) turns.push({ ask: it.kind === "user" ? it : null, items: [], seq: it.seq });
    if (it.kind !== "user") turns.at(-1).items.push(it);
  }
  // Subagents carry no link to the call that started them, so match by time.
  const spawns = items.filter((i) => i.kind === "tool" && SPAWNS.test(i.label));
  for (const c of d.children) {
    if (c.source === "guardian_review") continue;
    const call = spawns.findLast((s) => !s.child && s.ts <= c.started_at + 3000);
    if (call) call.child = c;
  }
  for (const t of turns) t.blocks = blocks(t.items);
  if (turns.length) turns.at(-1)[live ? "live" : "over"] = true;
  return turns;
}
/* A message is a reply when no more work follows it. Before a tool call it is
   commentary, and belongs to the work. */
function blocks(items) {
  const out = [];
  let work = [];
  const flush = () => { if (work.length) out.push({ work }); work = []; };
  let reply = true;
  const shown = new Set();
  for (const it of [...items].reverse()) {
    if (it.kind === "assistant" ? reply : it.kind === "error" || ASKS.test(it.label)) shown.add(it);
    if (it.kind !== "assistant") reply = it.kind === "note" || it.kind === "error" || it.kind === "compaction" || ASKS.test(it.label);
  }
  for (const it of items) {
    if (shown.has(it)) { flush(); out.push({ it }); } else work.push(it);
  }
  flush();
  return out;
}

/* ---------- Session view ---------- */
class SessionView {
  constructor(id, d, seq) {
    this.id = id;
    this.opened = new Set(); // work and steps the reader opened, by sequence number
    this.whole = new Map(); // full text of messages that were cut
    this.detail = new Map(); // loaded step details
    this.asked = new Set(); // records left out by default that a link points at
    this.set(d);
    $("main").innerHTML = `<div class="session"><nav class="rail" aria-label="Prompts"></nav><article><div class="about"></div><div class="talk"></div></article></div>
      <button class="btn jump" hidden>${icon("down")}Latest</button>`;
    this.talk = $(".talk");
    $("article").onclick = (e) => this.click(e);
    $(".rail").onclick = (e) => { const b = e.target.closest("[data-go]"); if (b) this.go(Number(b.dataset.go), false); };
    $(".jump").onclick = () => scrollTo(0, document.documentElement.scrollHeight);
    this.draw();
    if (seq) this.go(seq);
    else scrollTo(0, 0);
    this.track();
  }
  set(d) {
    this.d = d;
    this.turns = analyse(d, this.asked);
    this.bySeq = new Map();
    for (const i of d.items) for (const seq of [i.seq, i.result, ...(i.rest || [])]) if (seq) this.bySeq.set(seq, i);
  }
  update(d) {
    const pinned = scrollY + innerHeight > document.documentElement.scrollHeight - 60;
    this.set(d);
    this.draw();
    for (const seq of this.opened) { const it = this.bySeq.get(seq); if (it && this.detail.get(seq)?.result !== it.result) this.fill(it); }
    if (pinned) scrollTo(0, document.documentElement.scrollHeight);
    this.track();
  }
  draw() {
    const { session: s, children } = this.d;
    // This text gets pasted into a shell, so refuse IDs and paths that are not plain.
    const quote = (p) => `'${p.replace(/'/g, "'\\''")}'`;
    const plain = /^\w[\w.:-]*$/.test(s.session_id) && !/[\x00-\x1f\x7f-\x9f]/.test(s.cwd || "");
    const resume = !s.parent && plain && { claude: `claude --resume ${s.session_id}`, codex: `codex resume ${s.session_id}` }[s.agent];
    this.resume = resume && `${s.cwd ? `cd ${quote(s.cwd)} && ` : ""}${resume}`;
    const subs = children.filter((c) => c.source !== "guardian_review");
    const same = day.format(s.started_at) === day.format(s.last_event_at);
    const about = $(".about");
    const opened = $$("details[open]", about).map((x) => x.dataset.key);
    redraw(about, `<a class="up" href="${s.parent ? link(s.parent) : "#/"}">${icon("back")}${s.parent ? "Parent session" : "All sessions"}</a>
      <h1>${esc(titleOf(s))}</h1>
      <p class="facts">${esc(agentName(s.agent))} in <b>${esc(s.project)}</b> on ${esc(s.host)}<br>${day.format(s.started_at)}, ${clock.format(s.started_at)} to ${isLive(s) ? '<span class="live"></span>now' : `${same ? "" : `${day.format(s.last_event_at)}, `}${clock.format(s.last_event_at)}`}</p>
      ${resume ? `<button class="btn" data-resume title="${esc(this.resume)}">${icon("copy")}Copy command to resume</button>` : ""}
      ${s.summary ? `<details data-key="sum"><summary>${icon("chevron")}Summary</summary><p>${inline(s.summary)}</p></details>` : ""}
      ${subs.length ? `<details data-key="subs"><summary>${icon("chevron")}${n(subs.length, "subagent")}</summary><ul>${subs.map((c) => `<li><a href="${link(c.session_id)}">${esc(titleOf(c))}</a></li>`).join("")}</ul></details>` : ""}`);
    for (const k of opened) $(`details[data-key="${k}"]`, about)?.setAttribute("open", "");
    if (!this.turns.length) this.talk.innerHTML = '<p class="empty">Nothing was said in this session. It holds only internal records.</p>';
    else {
      if (!$(".turn", this.talk)) this.talk.innerHTML = "";
      this.turns.forEach((t, i) => this.drawTurn(t, i));
    }
    const asks = this.turns.filter((t) => t.ask);
    $(".session").classList.toggle("railed", asks.length > 2);
    redraw($(".rail"), `<h2>Prompts</h2>${asks.map((t) => `<button data-go="${t.seq}" data-key="${t.seq}">${esc(t.ask.text.slice(0, 140))}</button>`).join("")}`);
  }
  /* Only turns that changed are rebuilt, so the page never jumps while reading. */
  drawTurn(t, i) {
    let el = $(`[data-turn="${i}"]`, this.talk);
    if (!el) {
      el = document.createElement("section");
      el.className = "turn";
      el.dataset.turn = i;
      this.talk.append(el);
    }
    redraw(el, this.turnHtml(t));
  }
  prose(it) {
    const text = this.whole.get(it.seq) ?? it.text;
    return `<div class="prose">${markdown(text)}</div>${it.more && !this.whole.has(it.seq) ? `<button class="more" data-more="${it.seq}">Show the rest</button>` : ""}`;
  }
  when(it) { return `<button class="when" data-cite="${it.seq}" title="${full.format(it.ts)}. Click to copy a link to this message">${clock.format(it.ts)}</button>`; }
  turnHtml(t) {
    let html = "";
    if (t.ask) {
      const long = !this.opened.has(t.ask.seq) && (t.ask.text.length > 900 || t.ask.text.split("\n").length > 12);
      html += `<div class="ask" data-seq="${t.ask.seq}"><div class="by">${esc(t.ask.label || "You")}${this.when(t.ask)}</div><div class="${long ? "long" : ""}">${this.prose(t.ask)}</div>${long ? `<button class="more" data-ask="${t.ask.seq}">Show the whole prompt</button>` : ""}</div>`;
    }
    t.blocks.forEach((b, i) => {
      const last = i === t.blocks.length - 1;
      if (b.work) html += this.work(b.work, t.live && last);
      else if (b.it.kind === "error") html += `<p class="bad alert" data-seq="${b.it.seq}">${esc(b.it.text)}</p>`;
      else if (b.it.kind === "assistant") html += `<div class="say" data-seq="${b.it.seq}"><div class="by">${esc(agentName(this.d.session.agent))}${this.when(b.it)}</div>${this.prose(b.it)}</div>`;
      else {
        const said = [...(b.it.out || "").matchAll(/"="([^"]*)"/g)].map((m) => m[1]).join(", ") || b.it.out;
        html += `<div class="say" data-seq="${b.it.seq}"><div class="by">${esc(agentName(this.d.session.agent))} asked${this.when(b.it)}</div><div class="prose"><p>${esc(b.it.text)}</p></div>${said ? `<div class="ask"><div class="by">You answered</div><div class="prose">${esc(said)}</div></div>` : ""}
          <button class="more" data-step="${b.it.seq}" data-key="s${b.it.seq}" aria-expanded="${this.opened.has(b.it.seq)}">${this.opened.has(b.it.seq) ? "Hide" : "Show"} the full question and answer</button>
          ${this.opened.has(b.it.seq) ? `<div class="detail">${this.detail.get(b.it.seq)?.html || '<div class="sk"></div>'}</div>` : ""}</div>`;
      }
    });
    if (t.over && t.blocks.at(-1)?.work?.some((i) => i.kind === "tool")) html += '<p class="faint">The session ends here, without a reply.</p>';
    return html;
  }
  work(run, live) {
    const id = run[0].seq;
    const open = this.opened.has(`w${id}`);
    const tools = run.filter((i) => i.kind === "tool");
    const notes = run.filter((i) => i.kind === "note");
    const spent = run.reduce((t, i) => t + i.spent, 0);
    const name = tools.length ? `${live ? "Working" : "Worked"} for ${dur(Math.max(1000, spent))}, ${n(tools.length, "step")}` : notes.length ? esc(notes.at(-1).label) : live ? "Working" : `Thought for ${dur(Math.max(1000, spent))}`;
    const at = live && !open && tools.at(-1);
    return `<div class="work"><button class="fold" data-work="${id}" data-key="w${id}" aria-expanded="${open}">${icon("chevron")}${live ? '<span class="live"></span>' : ""}<span>${name}</span></button>
      ${at ? `<div class="at clip">${esc(short(at.label))} <code>${esc(at.text)}</code></div>` : ""}
      ${open ? `<div class="steps">${run.map((i) => this.step(i)).join("")}</div>` : ""}</div>`;
  }
  step(it) {
    if (it.kind === "assistant") return `<div class="aside" data-seq="${it.seq}">${this.prose(it)}</div>`;
    const open = this.opened.has(it.seq);
    const name = { thinking: "Thought", compaction: "Context summarized", note: it.label }[it.kind] || short(it.label);
    const time = it.running ? "running" : it.took == null ? "" : dur(it.took);
    return `<div class="step${it.kind === "tool" ? "" : " said"}" data-seq="${it.seq}"><button aria-expanded="${open}" data-step="${it.seq}" data-key="s${it.seq}">${icon("chevron")}<span class="name clip" title="${esc(it.label)}">${esc(name)}</span>
      <span class="arg clip">${esc(it.kind === "compaction" || it.kind === "note" ? "" : it.text.slice(0, 260))}</span><span class="dur">${it.failed ? '<span class="bad">failed</span> ' : ""}${time}</span></button>${open ? `<div class="detail">${this.detail.get(it.seq)?.html || '<div class="sk"></div>'}</div>` : ""}</div>`;
  }
  /* Which turn and which work block hold an item. */
  find(it) {
    const i = this.turns.findIndex((t) => t.ask === it || t.items.includes(it));
    return { i, work: this.turns[i]?.blocks.find((b) => b.work?.includes(it))?.work };
  }
  refresh(it) { const { i } = this.find(it); if (i >= 0) this.drawTurn(this.turns[i], i); }
  go(seq, flash = true) {
    let it = this.bySeq.get(seq);
    if (it && this.find(it).i < 0) {
      this.asked.add(it.seq);
      this.set(this.d);
      this.draw();
    }
    // Copies the server drops resolve to the item before them.
    if (!it || this.find(it).i < 0) it = this.d.items.findLast((i) => i.seq <= seq && this.find(i).i >= 0) || this.turns[0]?.ask;
    if (!it) return;
    const { work } = this.find(it);
    if (work) this.opened.add(`w${work[0].seq}`);
    if (work && it.kind !== "assistant") { this.opened.add(it.seq); this.fill(it); }
    this.refresh(it);
    const el = $(`[data-seq="${it.seq}"]`, this.talk);
    if (!el) return;
    scrollTo(0, scrollY + el.getBoundingClientRect().top - 76);
    if (flash) { $(".hit", this.talk)?.classList.remove("hit"); void el.offsetWidth; el.classList.add("hit"); }
  }
  prompt(by) {
    const asks = $$(".turn > .ask", this.talk);
    const at = asks.findLastIndex((a) => a.getBoundingClientRect().top < 90);
    const on = at >= 0 && asks[at].getBoundingClientRect().top < 60;
    asks[Math.max(0, Math.min(asks.length - 1, by < 0 && on ? at : at + by))]?.scrollIntoView();
  }
  track() {
    const asks = $$(".turn > .ask", this.talk);
    const at = asks.findLast((a) => a.getBoundingClientRect().top < innerHeight * 0.4) || asks[0];
    const b = at && $(`.rail [data-go="${at.dataset.seq}"]`);
    if (b && !b.hasAttribute("aria-current")) {
      $(".rail [aria-current]")?.removeAttribute("aria-current");
      b.setAttribute("aria-current", "true");
      const rail = $(".rail");
      if (b.offsetTop < rail.scrollTop || b.offsetTop + b.offsetHeight > rail.scrollTop + rail.clientHeight) rail.scrollTop = b.offsetTop - rail.clientHeight / 2;
    }
    $(".jump").hidden = scrollY + innerHeight * 2 > document.documentElement.scrollHeight;
  }
  async click(e) {
    const hit = (s) => e.target.closest(s);
    let b;
    if ((b = hit("[data-cite]"))) return copy(`${location.origin}${location.pathname}${link(this.id, b.dataset.cite)}`, "Link");
    if ((b = hit("[data-resume]"))) return copy(this.resume, `Command for ${this.d.session.host}`);
    if ((b = hit("[data-copy]"))) return copy($("pre, dl", b.closest(".part")).innerText, "Text");
    if ((b = hit("[data-ask]"))) { const it = this.bySeq.get(Number(b.dataset.ask)); this.opened.add(it.seq); return this.refresh(it); }
    if ((b = hit("[data-more]"))) {
      const it = this.bySeq.get(Number(b.dataset.more));
      b.textContent = "Loading…";
      try {
        const r = await readEvent(this.id, it.seq);
        this.whole.set(it.seq, r.text.replace(/<system-reminder>[\s\S]*?<\/system-reminder>/g, "").trim());
        this.opened.add(it.seq);
        this.refresh(it);
      } catch (err) { b.textContent = `Did not load: ${err.message}. Try again`; }
      return;
    }
    if ((b = hit("[data-work]"))) {
      const key = `w${b.dataset.work}`;
      if (!this.opened.delete(key)) this.opened.add(key);
      return this.refresh(this.bySeq.get(Number(b.dataset.work)));
    }
    if ((b = hit("[data-step]"))) {
      const it = this.bySeq.get(Number(b.dataset.step));
      if (!this.opened.delete(it.seq)) { this.opened.add(it.seq); this.fill(it); }
      this.refresh(it);
    }
  }
  async fill(it) {
    const had = this.detail.get(it.seq);
    if (it.kind === "assistant" || it.kind === "user" || (had && had.result === it.result)) return;
    let html;
    let result = it.result;
    try {
      if (it.kind !== "tool") html = `<div class="prose">${markdown(it.more ? (await readEvent(this.id, it.seq)).text : it.text)}</div>`;
      else {
        const [call, results] = await Promise.all([readEvent(this.id, it.seq), Promise.all(it.result ? [it.result, ...(it.rest || [])].map((seq) => readEvent(this.id, seq)) : [])]);
        const child = it.child ? `<a href="${link(it.child.session_id)}">Open this subagent's session</a>` : "";
        html = child + callHtml(it, call.text) + (results.length ? results.map(outputHtml).join("") : `<p class="faint">${it.running ? "Still running." : "No output was saved for this step."}</p>`);
      }
    } catch (e) {
      html = `<p class="bad">This step did not load. ${esc(e.message)}. Close it and open it again to retry.</p>`;
      result = NaN;
    }
    this.detail.set(it.seq, { html, result });
    if (this === current || !current) this.refresh(this.bySeq.get(it.seq));
  }
}
const part = (label, body) => `<div class="part"><div class="cap"><span>${label}</span><button data-copy>Copy</button></div>${body}</div>`;
function diff(before, after) {
  const [a, b] = [before ? before.split("\n") : [], after ? after.split("\n") : []];
  let s = 0;
  while (s < a.length && s < b.length && a[s] === b[s]) s++;
  let t = 0;
  while (t < a.length - s && t < b.length - s && a.at(-1 - t) === b.at(-1 - t)) t++;
  const line = (cls, mark) => (l) => `<span class="${cls}">${mark} ${esc(l)}</span>`;
  return `<pre class="diff">${[...a.slice(Math.max(0, s - 3), s).map(line("", " ")), ...a.slice(s, a.length - t).map(line("del", "-")), ...b.slice(s, b.length - t).map(line("add", "+")), ...(t ? a.slice(a.length - t).slice(0, 3).map(line("", " ")) : [])].join("")}</pre>`;
}
function callHtml(it, raw) {
  let args;
  try {
    const c = JSON.parse(raw);
    args = c.input ?? c.arguments ?? c.args ?? c.parameters ?? c;
    if (typeof args === "string") { try { args = JSON.parse(args); } catch { /* plain text */ } }
  } catch { args = raw; }
  if (typeof args !== "object" || !args) return part("Input", `<pre>${esc(args)}</pre>`);
  const rest = { ...args };
  let html = "";
  const file = args.file_path || args.filePath || args.path;
  const [before, after] = [args.old_string ?? args.oldString, args.new_string ?? args.newString];
  if (typeof before === "string" && typeof after === "string") {
    html += part(esc(file || "Edit"), diff(before, after));
    for (const k of ["old_string", "oldString", "new_string", "newString", "file_path", "filePath", "path"]) delete rest[k];
  }
  for (const k of ["command", "cmd", "CommandLine", "code", "sql", "content", "prompt", "input", "patch"]) {
    if (typeof rest[k] !== "string") continue;
    html += part({ content: esc(file || "Content"), prompt: "Prompt", sql: "Query", patch: "Patch", code: "Code", input: "Input" }[k] || "Command", `<pre>${esc(rest[k])}</pre>`);
    delete rest[k];
  }
  const left = Object.entries(rest).filter(([, v]) => v !== null && v !== "");
  if (left.length) html += `<dl>${left.map(([k, v]) => `<dt>${esc(k)}</dt><dd>${esc(typeof v === "string" ? v : JSON.stringify(v))}</dd>`).join("")}</dl>`;
  return html || '<p class="faint">Called without input.</p>';
}
function outputHtml({ text, cut }) {
  let t = text;
  try {
    const v = JSON.parse(text);
    if (Array.isArray(v) && v.some((p) => typeof p?.text === "string")) t = v.map((p) => p.text ?? `[${p.type || "attachment"}]`).join("");
    else if (typeof v === "object") t = JSON.stringify(v, null, 2);
  } catch { /* plain text */ }
  if (!t.trim()) return '<p class="faint">The call returned nothing.</p>';
  return part(cut ? "Output, first 256,000 characters" : "Output", `<pre>${esc(t)}</pre>`);
}

/* ---------- Search ---------- */
function palette(q = "") {
  const box = $("#palette");
  if (box.open) return;
  box.innerHTML = `<div class="q">${icon("search")}<input type="text" placeholder="Search prompts, replies and commands" aria-label="Search" autocomplete="off" spellcheck="false" value="${esc(q)}"><kbd>esc</kbd></div><div class="hits"></div>`;
  box.showModal();
  const input = $("input", box);
  const hits = $(".hits", box);
  let abort;
  let timer;
  let at = 0;
  const pick = (i) => {
    const all = $$("a", hits);
    if (!all.length) return;
    at = (i + all.length) % all.length;
    all.forEach((a, k) => a.setAttribute("aria-selected", String(k === at)));
    all[at].scrollIntoView({ block: "nearest" });
  };
  const run = async () => {
    const text = input.value.trim();
    abort?.abort();
    if (text.length < 2) { hits.innerHTML = ""; return; }
    const mine = (abort = new AbortController());
    if (!$("a", hits)) hits.innerHTML = '<p class="empty">Searching…</p>';
    try {
      const r = await get("find", { q: text }, mine.signal);
      const snip = (s) => esc(s).replace(/\u0001/g, "<mark>").replace(/\u0002/g, "</mark>");
      const kind = (h) => ({ user_message: "Prompt", assistant_message: "Reply", tool_call: "Command", tool_result: "Output" })[h.event_type] || "";
      // One entry per session: its best matches, each opening the exact place.
      const found = new Map(r.sessions.map((s) => [s.session_id, { s, events: [] }]));
      for (const e of r.events) {
        if (!found.has(e.session_id)) found.set(e.session_id, { s: e, events: [] });
        found.get(e.session_id).events.push(e);
      }
      const rank = (f) => (f.events.length ? r.events.indexOf(f.events[0]) : 1000);
      hits.innerHTML = [...found.values()].sort((a, b) => rank(a) - rank(b)).slice(0, 20).map(({ s, events }) => `<section>
          <a class="hit-s" href="${link(s.session_id)}"><b class="clip">${esc(titleOf(s))}</b><span class="faint clip">${s.project ? `${esc(s.project)}, ` : ""}${ago(s.ts_ms || s.last_event_at)}</span></a>
          ${events.slice(0, 3).map((e) => `<a class="hit-e" href="${link(e.session_id, e.seq)}"><span class="faint">${kind(e)}</span><span class="snip">${snip(e.snippet)}</span></a>`).join("")}</section>`).join("")
        || `<p class="empty">Nothing matches “${esc(text)}”. Try fewer words.</p>`;
      hits.scrollTop = 0;
      pick(0);
    } catch (e) {
      if (e.name !== "AbortError") hits.innerHTML = `<p class="empty">Search failed. ${esc(e.message)}.</p>`;
    }
  };
  input.oninput = () => { clearTimeout(timer); timer = setTimeout(run, 220); };
  input.onkeydown = (e) => {
    if (e.key === "ArrowDown") { e.preventDefault(); pick(at + 1); }
    if (e.key === "ArrowUp") { e.preventDefault(); pick(at - 1); }
    if (e.key === "Enter") $$("a", hits)[at]?.click();
  };
  box.onclick = (e) => { if (e.target === box || e.target.closest("a")) box.close(); };
  box.onclose = () => { abort?.abort(); clearTimeout(timer); };
  if (q) run();
}

/* ---------- Routing ---------- */
async function open() {
  const [path, query = ""] = location.hash.replace(/^#\/?/, "").split("?");
  const q = new URLSearchParams(query);
  const id = path.startsWith("session/") ? decodeURIComponent(path.slice(8)) : "";
  const seq = Number(q.get("seq")) || 0;
  if (id && id === route.id && current) { if (seq) current.go(seq); return; }
  const page = id ? "session" : path === "usage" ? "usage" : "";
  route = { id, page };
  current = null;
  $$("[data-nav]").forEach((a) => (a.dataset.nav === page ? a.setAttribute("aria-current", "page") : a.removeAttribute("aria-current")));
  document.title = page === "usage" ? "Usage · Agent Lake" : "Agent Lake · Bitter Memory";
  if (page === "usage") { scrollTo(0, 0); return usage(); }
  if (!id) {
    home();
    if (path === "search") palette(q.get("q") || "");
    return;
  }
  $("main").innerHTML = loading(12);
  scrollTo(0, 0);
  try {
    const d = await get("session", { id });
    if (route.id !== id) return;
    current = new SessionView(id, d, seq);
    document.title = `${titleOf(d.session)} · Agent Lake`;
  } catch (e) {
    if (route.id === id) failure(e, () => { route = {}; open(); });
  }
}
async function poll() {
  for (let i = 1; ; i++) {
    await sleep(5000);
    if (document.hidden || !token) continue;
    const view = current;
    if (view && (isLive(view.d.session) || i % 6 === 0)) {
      try {
        const d = await get("session", { id: view.id, known: view.d.version });
        if (view === current) d.unchanged ? view.draw() : view.update(d);
      } catch { /* the next poll retries */ }
    }
    if (i % 2 === 0 && $("#list") && !list.busy) loadList();
  }
}
function start() {
  frame();
  open();
}
addEventListener("hashchange", open);
addEventListener("scroll", () => {
  if ($("#list") && !route.page) { if (list.rows.length) list.y = scrollY; more(); }
  if (current && !current.ticking) {
    const view = current;
    view.ticking = true;
    requestAnimationFrame(() => { view.ticking = false; if (view === current) view.track(); });
  }
}, { passive: true });
addEventListener("keydown", (e) => {
  if (e.key === "k" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); return palette(); }
  if (e.metaKey || e.ctrlKey || e.altKey || /^(INPUT|TEXTAREA|SELECT)$/.test(e.target.tagName) || $("#palette").open || !token) return;
  if (e.key === "/") { e.preventDefault(); palette(); }
  if (e.key === "j") current?.prompt(1);
  if (e.key === "k") current?.prompt(-1);
});
(async () => {
  const u = new URL(location.href);
  if (u.searchParams.get("token")) {
    token = u.searchParams.get("token");
    store.set("bm_token", token);
    u.searchParams.delete("token");
    history.replaceState(null, "", u);
  }
  poll();
  if (!token && !(await tailnetToken())) return login();
  start();
})();
