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
  if (s < 60) return "now";
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}
const isLive = (s) => now() - s.last_event_at < 180000;
const agentTag = (a) => `<span class="agent" data-agent="${esc(a)}">${esc(a)}</span>`;
const titleOf = (s) => s.title || (s.source === "guardian_review" ? "Approval review" : s.parent ? "Subagent" : "Untitled session");
const link = (id, seq) => `#/session/${encodeURIComponent(id)}${seq ? `?seq=${seq}` : ""}`;
const untimed = (it) => (it.result ? "duration not saved" : "no result saved");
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
function tip(html, x, y) {
  const t = $("#tip");
  t.hidden = !html;
  if (!html) return;
  t.innerHTML = html;
  const r = t.getBoundingClientRect();
  t.style.left = `${Math.min(innerWidth - r.width - 8, Math.max(8, x + 12))}px`;
  t.style.top = `${y + r.height + 24 > innerHeight ? y - r.height - 12 : y + 16}px`;
}

/* ---------- Markdown: escape first, then format ---------- */
function inline(s) {
  const codes = [];
  let h = esc(s).replace(/(`+)([^`]|[^`][\s\S]*?[^`])\1(?!`)/g, (_, _t, c) => `\u0000${codes.push(c) - 1}\u0000`);
  h = h
    .replace(/\[([^\]\n]+)\]\((https?:\/\/[^\s)]+)\)/g, '<a href="$2" target="_blank" rel="noreferrer">$1</a>')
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
  $("#app").removeAttribute("data-view");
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

/* ---------- Shell and session list ---------- */
const list = { rows: [], next: null, kids: new Map(), open: new Set(), agent: "", host: "", project: "", sources: [] };
let current = null; // the open session's view
let route = {};

function shell() {
  $("#app").innerHTML = `<aside>
    <div class="brand"><a href="#/">${icon("lake")}Agent Lake</a>
      <button class="btn icon bare" id="theme" title="Switch theme" aria-label="Switch theme">${icon("theme")}</button></div>
    <button class="finder" id="finder">${icon("search")}<span>Search everything</span><kbd>/</kbd></button>
    <div class="filters">
      <select id="fAgent" aria-label="Agent"></select><select id="fHost" aria-label="Host"></select>
      <div class="chip" id="fProject" hidden></div></div>
    <nav class="list" id="list" aria-label="Sessions">${'<div class="sk"></div>'.repeat(9)}</nav></aside><main></main>`;
  $("#finder").onclick = () => palette();
  $("#theme").onclick = () => {
    const dark = getComputedStyle(document.documentElement).colorScheme === "dark" || (!document.documentElement.dataset.theme && matchMedia("(prefers-color-scheme: dark)").matches);
    document.documentElement.dataset.theme = dark ? "light" : "dark";
    store.set("bm_theme", document.documentElement.dataset.theme);
    current?.strip.draw();
  };
  $("#fAgent").onchange = (e) => filter({ agent: e.target.value });
  $("#fHost").onchange = (e) => filter({ host: e.target.value });
  const el = $("#list");
  el.onclick = async (e) => {
    const b = e.target.closest(".kids");
    if (!b) return;
    e.preventDefault();
    const id = b.dataset.id;
    if (list.open.delete(id)) return drawList();
    list.open.add(id);
    if (!list.kids.has(id)) list.kids.set(id, (await get("sessions", { parent: id, limit: 200 })).sessions);
    drawList();
  };
  el.onscroll = () => {
    if (list.next && !list.busy && el.scrollTop + el.clientHeight > el.scrollHeight - 500) loadList(true);
  };
}
function filter(change) {
  Object.assign(list, change, { rows: [], next: null });
  drawFilters();
  $("#list").scrollTop = 0;
  loadList();
}
function drawFilters() {
  const options = (key, all) => {
    const values = [...new Set(list.sources.map((s) => s[key]))].sort();
    return `<option value="">${all}</option>${values.map((v) => `<option${v === list[key] ? " selected" : ""}>${esc(v)}</option>`).join("")}`;
  };
  $("#fAgent").innerHTML = options("agent", "All agents");
  $("#fHost").innerHTML = options("host", "All hosts");
  $("#fAgent").classList.toggle("on", list.agent !== "");
  $("#fHost").classList.toggle("on", list.host !== "");
  const p = $("#fProject");
  p.hidden = !list.project;
  p.innerHTML = `<span class="clip">Project: ${esc(list.project)}</span><button class="more">Clear</button>`;
  $("button", p).onclick = () => filter({ project: "" });
}
async function loadList(append = false) {
  const asked = `${list.agent}|${list.host}|${list.project}`;
  list.busy = true;
  try {
    const limit = append ? 60 : Math.min(200, Math.max(60, list.next || 0));
    const r = await get("sessions", { agent: list.agent, host: list.host, project: list.project, offset: append ? list.next : 0, limit });
    if (asked !== `${list.agent}|${list.host}|${list.project}`) return;
    const fresh = new Set(r.sessions.map((s) => s.session_id));
    const rest = list.rows.filter((s) => !fresh.has(s.session_id));
    if (append) list.rows = [...rest, ...r.sessions];
    else list.rows = [...r.sessions, ...(list.next > limit ? rest : [])];
    if (append || !(list.next > limit)) list.next = r.next;
    drawList();
  } catch (e) {
    if (!list.rows.length && $("#list")) $("#list").innerHTML = `<p class="empty">Sessions did not load. ${esc(e.message)}.</p>`;
  } finally {
    list.busy = false;
  }
}
function rowHtml(s) {
  const here = route.id === s.session_id ? ' aria-current="page"' : "";
  const open = list.open.has(s.session_id);
  const kids = s.children
    ? `<button class="kids" data-id="${esc(s.session_id)}" aria-expanded="${open}" aria-label="${n(s.children, "subagent")}" title="${n(s.children, "subagent")}">${icon("chevron")}${s.children}</button>`
    : "<span></span>";
  return `<a class="row" href="${link(s.session_id)}" title="${esc(titleOf(s))}"${here}><span class="t clip">${esc(titleOf(s))}</span>
    <time>${isLive(s) ? '<span class="live" title="Active in the last 3 minutes"></span>' : ""}${ago(s.last_event_at)}</time>
    <span class="m clip">${agentTag(s.agent)}<span class="clip">${esc(s.parent || s.source ? s.source || "" : `${s.project} on ${s.host}`)}</span></span>${kids}</a>
    ${open && s.children ? `<div class="nest">${(list.kids.get(s.session_id) || []).map(rowHtml).join("")}</div>` : ""}`;
}
function drawList() {
  const el = $("#list");
  if (!el) return;
  let last = "";
  const today = day.format(now());
  const yesterday = day.format(now() - 86400000);
  const html = list.rows.map((s) => {
    const d = day.format(s.last_event_at);
    const head = d === last ? "" : `<div class="day">${d === today ? "Today" : d === yesterday ? "Yesterday" : d}</div>`;
    last = d;
    return head + rowHtml(s);
  }).join("");
  const top = el.scrollTop;
  el.innerHTML = html || '<p class="empty">No sessions match these filters.</p>';
  el.scrollTop = top;
}

/* ---------- Fleet ---------- */
let hours = 24;
async function fleet(quiet) {
  const main = $("main");
  const want = hours;
  // A new time range keeps the current view, dimmed, until its data arrives.
  if (!quiet && $(".lanes", main)) {
    $(".page", main).setAttribute("aria-busy", "true");
    $$(".head [data-h]", main).forEach((b) => b.setAttribute("aria-pressed", Number(b.dataset.h) === want));
  } else if (!quiet) main.innerHTML = `<div class="page"><h1>Fleet</h1>${'<div class="sk"></div>'.repeat(8)}</div>`;
  let f;
  try {
    f = await get("fleet", { hours: want });
  } catch (e) {
    if (!quiet && want === hours && !route.id) failure(e, () => fleet());
    return;
  }
  if (route.id || want !== hours) return;
  list.sources = f.sources;
  drawFilters();
  const live = f.sessions.filter(isLive);
  const hosts = new Map();
  for (const s of f.sessions) if (s.bins) hosts.set(s.host, [...(hosts.get(s.host) || []), s]);
  const lanes = [...hosts].sort((a, b) => b[1].length - a[1].length);
  const gaps = want > 24 ? 7 : 6;
  const ticks = Array.from({ length: gaps + 1 }, (_, i) => f.from + ((f.now - f.from) * i) / gaps);
  const agents = [...new Set(f.sessions.map((s) => s.agent))].sort();
  const page = $(".page", main);
  const top = quiet && page ? page.scrollTop : 0;
  main.innerHTML = `<div class="page">
    <div class="head"><h1>Fleet</h1><div class="seg" role="group" aria-label="Time range">
      ${[[6, "6 hours"], [24, "24 hours"], [168, "7 days"]].map(([h, l]) => `<button data-h="${h}" aria-pressed="${h === hours}">${l}</button>`).join("")}</div>
      <button class="btn only-small" id="toList">Sessions</button></div>
    <p class="lead">${n(lanes.reduce((sum, [, s]) => sum + s.length, 0), "session")}${f.sessions.length === 600 ? " or more" : ""} on ${n(hosts.size, "host")}. ${live.length ? nf.format(live.length) : "None"} active in the last 3 minutes.</p>
    ${live.length ? `<div class="now">${live.map((s) => rowHtml({ ...s, children: 0, parent: null })).join("")}</div>` : ""}
    <div class="lanes">${lanes.map(([host, sessions]) => lane(host, sessions)).join("")}
      <div class="axis"><div></div><div>${ticks.map((t, i) => `<span style="left:${(i / gaps) * 100}%">${i === gaps ? "Now" : hours > 24 ? day.format(t) : clock.format(t)}</span>`).join("")}</div></div></div>
    <div class="legend">${agents.map(agentTag).join("")}<span class="faint">Each bar is a session. Solid parts are when it was working.</span></div>
    <h2>Tokens by model</h2>${usageTable(f.usage)}
    <h2>Last heard from</h2>${sourceTable(f.sources)}</div>`;
  $(".page").scrollTop = top;
  $$(".head [data-h]").forEach((b) => { b.onclick = () => { hours = Number(b.dataset.h); fleet(); }; });
  $("#toList").onclick = () => { $("#app").dataset.view = "list"; };
  const byId = new Map(f.sessions.map((s) => [s.session_id, s]));
  const box = $(".lanes");
  box.onpointermove = (e) => {
    const s = byId.get(e.target.closest("a")?.dataset.id);
    tip(s && `<b>${esc(titleOf(s))}</b>${esc(s.agent)}, ${esc(s.project)}<br>${n(s.turn_count, "prompt")}, last active ${full.format(s.last_event_at)}`, e.clientX, e.clientY);
  };
  box.onpointerleave = () => tip();
}
function lane(host, sessions) {
  // Pack bars so sessions that overlap in time sit on separate rows.
  const ends = [];
  const bars = sessions.map((s) => ({ s, a: s.bins[0][0], b: s.bins.at(-1)[0] + 1 })).sort((x, y) => x.a - y.a);
  for (const bar of bars) {
    let r = ends.findIndex((end) => end < bar.a);
    if (r < 0) r = ends.length;
    ends[r] = bar.b;
    bar.r = r;
  }
  // A burst of parallel sessions gets thinner bars instead of a taller page.
  const step = Math.max(2.5, Math.min(9, 126 / ends.length));
  const thick = step > 5 ? step - 2 : step - 0.7;
  const h = ends.length * step;
  const svg = bars.map(({ s, a, b, r }) => `<a href="${link(s.session_id)}" data-id="${esc(s.session_id)}" data-agent="${esc(s.agent)}" aria-label="${esc(titleOf(s))}">
    <rect class="base" x="${a}" y="${r * step}" width="${b - a}" height="${thick}"/>${s.bins.map(([x, c]) => `<rect x="${x}" y="${r * step}" width="1.02" height="${thick}" opacity="${c > 40 ? 1 : c > 8 ? 0.75 : 0.5}"/>`).join("")}</a>`).join("");
  return `<div class="lane"><div><div class="who clip" title="${esc(host)}">${esc(host)}</div><div class="faint">${n(sessions.length, "session")}</div></div>
    <svg viewBox="0 0 145 ${h}" height="${h}" preserveAspectRatio="none">${svg}</svg></div>`;
}
function usageTable(rows) {
  if (!rows.length) return '<p class="empty">No agent reported token use in this window.</p>';
  return `<div class="scroll"><table><thead><tr><th>Agent</th><th>Model</th><th class="r">Calls</th><th class="r">New input</th><th class="r">Cache reads</th><th class="r">Output</th><th class="r">Reported cost</th></tr></thead><tbody>
    ${rows.map((u) => `<tr><td>${agentTag(u.agent)}</td><td>${u.model ? esc(u.model) : '<span class="faint">Not reported</span>'}</td><td class="r">${nf.format(u.calls)}</td>
      ${[u.input, u.cache_read, u.output].map((v) => `<td class="r" title="${nf.format(v || 0)}">${v == null ? "–" : compact.format(v)}</td>`).join("")}
      <td class="r">${u.priced ? `$${u.cost.toFixed(2)}` : '<span class="faint">–</span>'}</td></tr>`).join("")}</tbody></table></div>`;
}
function sourceTable(rows) {
  const agents = [...new Set(rows.map((r) => r.agent))].map((a) => [a, rows.filter((r) => r.agent === a).reduce((t, r) => t + r.events, 0)]).sort((a, b) => b[1] - a[1]).map((a) => a[0]);
  const hosts = [...new Set(rows.map((r) => r.host))].sort((a, b) => Math.max(...rows.filter((r) => r.host === b).map((r) => r.latest)) - Math.max(...rows.filter((r) => r.host === a).map((r) => r.latest)));
  return `<div class="scroll"><table><thead><tr><th>Host</th>${agents.map((a) => `<th>${agentTag(a)}</th>`).join("")}</tr></thead><tbody>
    ${hosts.map((h) => `<tr><td>${esc(h)}</td>${agents.map((a) => {
      const r = rows.find((x) => x.host === h && x.agent === a);
      return `<td class="num">${r ? `<span title="${n(r.sessions, "session")}, ${n(r.events, "event")}, last ${full.format(r.latest)}">${now() - r.latest < 60000 ? "now" : `${ago(r.latest)} ago`}</span>` : ""}</td>`;
    }).join("")}</tr>`).join("")}</tbody></table></div>`;
}
function failure(e, retry) {
  $("main").innerHTML = `<div class="page"><p class="empty">This did not load. ${esc(e.message)}.<br><button class="btn">Try again</button></p></div>`;
  $("main .btn").onclick = retry;
}

/* ---------- Session model ---------- */
const ASKS = /^(AskUserQuestion|ExitPlanMode|request_user_input|ask_user|question)$/;
const SPAWNS = /^(Agent|Task|spawn_agent|task)$/;
const IDLE = 15 * 60000;

/* Attribute every moment to the model, a tool, or waiting. */
function analyse(d) {
  const { items, session, children } = d;
  const segments = [];
  const turns = [];
  const live = isLive(session);
  let end = items[0]?.ts ?? 0;
  const lastTool = items.findLast((i) => i.kind === "tool");
  for (const it of items) {
    const gap = it.ts - end;
    if (gap > 0) {
      const waited = it.kind === "user" || it.kind === "note" || gap > IDLE;
      segments.push({ a: end, b: it.ts, kind: waited ? "wait" : "model", it });
      if (!waited && it.kind !== "tool") it.took = gap;
    }
    end = Math.max(end, it.ts);
    if (it.kind === "tool") {
      it.running = !it.end && !it.result && live && it === lastTool;
      const stop = it.end ?? (it.running ? now() : it.ts);
      it.took = it.end || it.running ? stop - it.ts : null;
      segments.push({ a: it.ts, b: stop, kind: ASKS.test(it.label) ? "wait" : "tool", it });
      end = Math.max(end, stop);
    }
    if (it.kind === "user" || !turns.length) turns.push({ ask: it.kind === "user" ? it : null, items: [], seq: it.seq, a: it.ts });
    if (it !== turns.at(-1).ask) turns.at(-1).items.push(it);
    turns.at(-1).b = end;
  }
  // Subagents carry no link to the call that started them, so match by time.
  const spawns = items.filter((i) => i.kind === "tool" && SPAWNS.test(i.label));
  for (const c of children) {
    if (c.source === "guardian_review") continue;
    const call = spawns.findLast((s) => !s.child && s.ts <= c.started_at + 3000);
    if (call) call.child = c;
  }
  // Parallel calls count once: total the time covered, not the sum.
  const cover = (kind) => {
    let sum = 0;
    let to = -Infinity;
    for (const s of segments.filter((x) => x.kind === kind).sort((x, y) => x.a - y.a)) {
      sum += Math.max(0, s.b - Math.max(s.a, to));
      to = Math.max(to, s.b);
    }
    return sum;
  };
  const tools = items.filter((i) => i.kind === "tool");
  return { segments, turns, tools, a: items[0]?.ts ?? 0, b: end, time: { model: cover("model"), tool: cover("tool"), wait: cover("wait") }, failed: tools.filter((t) => t.failed).length };
}

/* ---------- Timeline strip ---------- */
class Strip {
  constructor(canvas, view) {
    this.c = canvas;
    this.v = view;
    this.zoom = [0, 1];
    this.hits = [];
    canvas.onpointerdown = (e) => { this.drag = [e.offsetX, e.offsetX]; canvas.setPointerCapture(e.pointerId); };
    canvas.onpointermove = (e) => this.move(e);
    canvas.onpointerup = (e) => this.up(e);
    canvas.onpointercancel = () => { this.drag = null; this.draw(); };
    canvas.onpointerleave = () => tip();
    canvas.ondblclick = () => this.reset();
    this.ro = new ResizeObserver(() => this.draw());
    this.ro.observe(canvas);
  }
  reset() { this.zoom = [0, 1]; this.draw(); this.v.drawBar(); }
  /* Waiting shrinks to a sliver, so the axis shows working time. */
  scale() {
    const { a, b, segments, time } = this.v.m;
    const sliver = Math.max(1000, (time.model + time.tool) * 0.012);
    const waits = [];
    let busy = a;
    for (const s of [...segments].sort((x, y) => x.a - y.a)) {
      if (s.kind === "wait" && s.a >= busy && s.b - s.a > sliver) waits.push(s);
      busy = Math.max(busy, s.b);
    }
    const knots = [[a, 0]];
    let u = 0;
    let t = a;
    for (const w of waits) {
      u += w.a - t;
      knots.push([w.a, u]);
      u += sliver;
      knots.push([w.b, u]);
      t = w.b;
    }
    u += Math.max(1, b - t);
    knots.push([Math.max(b, t + 1), u]);
    this.knots = knots;
    this.units = u;
    this.waits = waits;
  }
  lerp(v, from, to) {
    const k = this.knots;
    let i = k.findIndex((p, j) => j > 0 && v <= p[from]);
    if (i < 0) i = k.length - 1;
    const [p, q] = [k[i - 1], k[i]];
    return q[from] === p[from] ? q[to] : p[to] + ((v - p[from]) / (q[from] - p[from])) * (q[to] - p[to]);
  }
  x(ts) { return this.left + ((this.lerp(ts, 0, 1) / this.units - this.zoom[0]) / (this.zoom[1] - this.zoom[0])) * (this.w - this.left - 6); }
  ts(x) { return this.lerp((this.zoom[0] + (Math.max(0, x - this.left) / (this.w - this.left - 6)) * (this.zoom[1] - this.zoom[0])) * this.units, 1, 0); }
  draw() {
    const { m, d } = this.v;
    const css = getComputedStyle(document.documentElement);
    const probe = this.v.probe;
    const col = (name) => { probe.style.color = `var(--${name})`; return getComputedStyle(probe).color; };
    this.w = this.c.clientWidth;
    if (!this.w || !d.items.length) return;
    this.left = this.w < 560 ? 0 : 74;
    this.scale();
    const kids = d.children.filter((c) => c.source !== "guardian_review");
    const pack = (rows, max) => {
      const ends = [];
      for (const r of rows) {
        let i = ends.findIndex((e) => e <= r.a);
        if (i < 0) i = ends.length < max ? ends.length : ends.indexOf(Math.min(...ends));
        ends[i] = r.b;
        r.row = i;
      }
      return Math.max(1, ends.length);
    };
    const tools = m.segments.filter((s) => s.kind === "tool");
    const toolRows = pack(tools, 4);
    const subs = kids.map((c) => ({ a: c.started_at, b: Math.max(c.last_event_at, c.started_at + 1000), c }));
    const subRows = subs.length ? pack(subs, 6) : 0;
    const usage = d.usage.filter((u) => u.context > 0);
    const y = { model: 14, tool: 30 };
    y.sub = y.tool + toolRows * 8 + 6;
    y.ctx = y.sub + (subRows ? subRows * 6 + 8 : 0);
    const ctxH = usage.length > 1 ? 24 : 0;
    y.axis = y.ctx + (ctxH ? ctxH + 6 : 0);
    const h = y.axis + 17;
    const dpr = devicePixelRatio || 1;
    this.c.style.height = `${h}px`;
    this.c.width = this.w * dpr;
    this.c.height = h * dpr;
    const g = this.c.getContext("2d");
    g.scale(dpr, dpr);
    g.font = `11px ${css.getPropertyValue("--sans")}`;
    g.textBaseline = "middle";
    const C = Object.fromEntries(["model", "tool", "sub", "bad", "line", "faint", "text", "you", "bg"].map((k) => [k, col(k)]));
    this.hits = [];
    g.save();
    g.beginPath();
    g.rect(this.left, 0, this.w - this.left, h);
    g.clip();
    const turn = m.turns[this.v.at];
    if (turn) {
      g.fillStyle = C.you;
      const x = this.x(turn.a);
      g.fillRect(x, 0, Math.max(3, this.x(turn.b) - x), y.axis);
    }
    g.strokeStyle = C.line;
    g.lineWidth = 1;
    for (const s of this.waits) {
      const [x1, x2] = [this.x(s.a), this.x(s.b)];
      g.save();
      g.beginPath();
      g.rect(x1, 8, x2 - x1, y.axis - 10);
      g.clip();
      g.beginPath();
      for (let x = x1 - y.axis; x < x2; x += 4) { g.moveTo(x, y.axis); g.lineTo(x + y.axis, 0); }
      g.stroke();
      g.restore();
      this.hits.push({ x1, x2, y1: 8, y2: y.axis, s });
    }
    const block = (s, top, height, fill) => {
      const x1 = this.x(s.a);
      const x2 = Math.max(x1 + 1, this.x(s.b));
      if (x2 < this.left || x1 > this.w) return;
      g.fillStyle = fill;
      g.fillRect(x1, top, x2 - x1 > 3 ? x2 - x1 - 0.5 : x2 - x1, height);
      this.hits.push({ x1: x1 - 1, x2: x2 + 1, y1: top - 1, y2: top + height + 1, s });
    };
    for (const s of m.segments) if (s.kind === "model") block(s, y.model, 11, C.model);
    for (const s of tools) if (!s.it.failed) block(s, y.tool + s.row * 8, 7, C.tool);
    for (const s of tools) if (s.it.failed) block(s, y.tool + s.row * 8, 7, C.bad);
    for (const s of subs) block(s, y.sub + s.row * 6, 5, C.sub);
    if (ctxH) {
      const max = Math.max(...usage.map((u) => u.context));
      g.beginPath();
      g.moveTo(this.x(usage[0].ts), y.ctx + ctxH);
      let py = y.ctx + ctxH;
      for (const u of usage) {
        g.lineTo(this.x(u.ts), py);
        py = y.ctx + ctxH - (u.context / max) * ctxH;
        g.lineTo(this.x(u.ts), py);
      }
      const x = this.x(m.b);
      g.lineTo(x, py);
      g.lineTo(x, y.ctx + ctxH);
      g.globalAlpha = 0.22;
      g.fillStyle = C.text;
      g.fill();
      g.globalAlpha = 1;
      this.hits.push({ x1: this.left, x2: this.w, y1: y.ctx, y2: y.ctx + ctxH, usage });
    }
    g.fillStyle = C.text;
    for (const t of m.turns) {
      if (!t.ask) continue;
      const x = this.x(t.a);
      g.beginPath();
      g.moveTo(x - 4, 0);
      g.lineTo(x + 4, 0);
      g.lineTo(x, 7);
      g.fill();
      this.hits.push({ x1: x - 5, x2: x + 5, y1: 0, y2: 10, turn: t });
    }
    g.fillStyle = C.faint;
    const steps = Math.max(2, Math.floor((this.w - this.left) / 130));
    for (let i = 0; i <= steps; i++) {
      const x = this.left + ((this.w - this.left - 6) * i) / steps;
      g.textAlign = i === 0 ? "left" : i === steps ? "right" : "center";
      g.fillText(clock.format(this.ts(x)), x, y.axis + 7);
    }
    if (this.drag && Math.abs(this.drag[1] - this.drag[0]) > 4) {
      g.globalAlpha = 0.18;
      g.fillStyle = C.text;
      g.fillRect(Math.min(...this.drag), 0, Math.abs(this.drag[1] - this.drag[0]), y.axis);
      g.globalAlpha = 1;
    }
    g.restore();
    if (this.left) {
      g.fillStyle = C.faint;
      g.textAlign = "left";
      g.fillText("Model", 0, y.model + 6);
      g.fillText("Tools", 0, y.tool + 5);
      if (subRows) g.fillText("Subagents", 0, y.sub + 4);
      if (ctxH) g.fillText("Context", 0, y.ctx + ctxH - 6);
    }
  }
  at(e) {
    let best;
    for (const h of this.hits) if (e.offsetX >= h.x1 && e.offsetX <= h.x2 && e.offsetY >= h.y1 && e.offsetY <= h.y2) best = h;
    return best;
  }
  move(e) {
    if (this.drag) { this.drag[1] = e.offsetX; tip(); return this.draw(); }
    const h = this.at(e);
    if (!h) return tip();
    let html;
    if (h.turn) html = `<b>${esc(h.turn.ask.text.slice(0, 160))}</b>Took ${dur(h.turn.b - h.turn.a)}`;
    else if (h.usage) {
      const t = this.ts(e.offsetX);
      const u = h.usage.findLast((x) => x.ts <= t) || h.usage[0];
      html = `<b>${compact.format(u.context)} tokens in context</b>${esc(u.model || "")}`;
    } else if (h.s.c) html = `<b>${esc(titleOf(h.s.c))}</b>Subagent, ${dur(h.s.b - h.s.a)}`;
    else if (h.s.kind === "wait") {
      const { it, a, b } = h.s;
      // An idle gap can also end in a question. Only the question's own time starts with it.
      const asked = ASKS.test(it.label) && a === it.ts;
      const why = asked || (it.kind === "user" && !it.label) ? "Waiting for you" : it.kind === "user" ? "Waiting for the next prompt" : "Idle";
      html = `<b>${why} for ${dur(b - a)}</b>${full.format(a)}`;
    }
    else if (h.s.kind === "model") html = `<b>Model worked for ${dur(h.s.b - h.s.a)}</b>${clock.format(h.s.a)}`;
    else html = `<b>${esc(h.s.it.label)}, ${h.s.it.took == null ? untimed(h.s.it) : dur(h.s.it.took)}${h.s.it.failed ? ", failed" : ""}</b>${esc(h.s.it.text.slice(0, 180))}`;
    tip(html, e.clientX, e.clientY);
  }
  up(e) {
    const [a, b] = this.drag || [0, 0];
    this.drag = null;
    if (Math.abs(b - a) > 8) {
      const width = this.w - this.left - 6;
      const u = (x) => this.zoom[0] + (Math.min(width, Math.max(0, x - this.left)) / width) * (this.zoom[1] - this.zoom[0]);
      const z = [u(Math.min(a, b)), u(Math.max(a, b))];
      if (z[1] - z[0] > 1e-4) this.zoom = z;
      this.draw();
      this.v.drawBar();
      return;
    }
    this.draw();
    const h = this.at(e);
    if (h?.s?.c) location.hash = link(h.s.c.session_id);
    else if (h?.turn) this.v.go(h.turn.seq);
    else if (h?.s) this.v.go(h.s.it.seq);
    else {
      const t = this.ts(e.offsetX);
      const it = this.v.d.items.findLast((i) => i.ts <= t);
      if (it) this.v.go(it.seq);
    }
  }
}

/* ---------- Session view ---------- */
class SessionView {
  constructor(id, d, seq) {
    this.id = id;
    this.mode = "read";
    this.openSteps = new Set();
    this.openGroups = new Set();
    this.at = 0;
    this.sort = "took";
    this.set(d);
    this.mount();
    if (seq) this.go(seq);
  }
  set(d) {
    this.d = d;
    this.m = analyse(d);
    this.bySeq = new Map();
    for (const i of d.items) {
      this.bySeq.set(i.seq, i);
      for (const seq of [i.result, ...(i.rest || [])]) if (seq) this.bySeq.set(seq, i);
    }
  }
  mount() {
    const main = $("main");
    main.innerHTML = `<header class="shead"></header><div class="bar"></div>
      <div class="body"><div class="wrap"><div class="scroller" tabindex="-1"></div><button class="btn jump" hidden>Go to latest</button></div>
      <nav class="rail" aria-label="Outline"></nav></div><span class="probe" hidden></span>`;
    this.probe = $(".probe", main);
    this.scroller = $(".scroller", main);
    this.scroller.onscroll = () => {
      if (this.ticking) return;
      this.ticking = true;
      requestAnimationFrame(() => { this.ticking = false; this.track(); });
    };
    this.scroller.onclick = (e) => this.click(e);
    $(".jump", main).onclick = () => this.bottom();
    this.mountBar();
    this.drawHead();
    this.drawBody();
    this.drawRail();
    this.track(true);
  }
  drawHead() {
    const { session: s, usage, children } = this.d;
    const { time, tools, failed, b } = this.m;
    const out = usage.reduce((t, u) => t + (u.output || 0), 0);
    const peak = Math.max(0, ...usage.map((u) => u.context || 0));
    const priced = usage.filter((u) => u.cost != null);
    const models = [...new Set(usage.map((u) => u.model).filter(Boolean))];
    // This text gets pasted into a shell, so refuse IDs and paths that are not plain.
    const quote = (p) => `'${p.replace(/'/g, "'\\''")}'`;
    const plain = /^\w[\w.:-]*$/.test(s.session_id) && !/[\x00-\x1f\x7f-\x9f]/.test(s.cwd || "");
    const resume = !s.parent && plain && { claude: `claude --resume ${s.session_id}`, codex: `codex resume ${s.session_id}` }[s.agent];
    const subs = children.filter((c) => c.source !== "guardian_review").length;
    const old = $("#strip");
    const head = $(".shead");
    head.innerHTML = `<div class="head"><button class="btn icon bare only-small" id="back" aria-label="Back to sessions">${icon("back")}</button>
        <h1 class="clip" title="${esc(titleOf(s))}">${esc(titleOf(s))}</h1>
        ${resume ? '<button class="btn resume" title="Copy the command that reopens this session on its host">Copy resume command</button>' : ""}
        <button class="btn icon cite" title="Copy session ID" aria-label="Copy session ID">${icon("copy")}</button></div>
      <div class="facts"><span>${isLive(s) ? '<span class="live"></span> ' : ""}${agentTag(s.agent)}</span>
        ${s.parent ? `<a href="${link(s.parent)}">Open parent session</a>` : ""}
        <button class="project" title="Show only this project">${esc(s.project)}</button><span>${esc(s.host)}</span>
        ${s.branch ? `<span class="mono clip">${esc(s.branch)}</span>` : ""}<span class="num">${day.format(s.started_at)}, ${clock.format(s.started_at)}</span>
        ${models.length ? `<span>${esc(models.slice(0, 3).join(", "))}${models.length > 3 ? ` and ${models.length - 3} more` : ""}</span>` : ""}</div>
      <div class="split"><span><i style="--c:var(--model)"></i>Model <b>${dur(time.model)}</b></span>
        <span><i style="--c:var(--tool)"></i>Tools <b>${dur(time.tool)}</b> ${n(tools.length, "call")}${failed ? `, <span class="bad">${nf.format(failed)} failed</span>` : ""}</span>
        ${subs ? `<span><i style="--c:var(--sub)"></i>Subagents <b>${nf.format(subs)}</b></span>` : ""}
        <span><i class="wait"></i>Waiting <b>${dur(time.wait)}</b></span>
        ${out ? `<span>Output <b>${compact.format(out)}</b> tokens</span>` : ""}${peak ? `<span>Peak context <b>${compact.format(peak)}</b></span>` : ""}
        ${priced.length ? `<span>Reported cost <b>$${priced.reduce((t, u) => t + u.cost, 0).toFixed(2)}</b></span>` : ""}</div>
      <canvas id="strip" role="img" aria-label="Timeline from ${full.format(this.m.a)} to ${full.format(b)}. The Calls view lists the same calls as a table."></canvas>`;
    const zoom = old && this.strip ? this.strip.zoom : [0, 1];
    this.strip?.ro.disconnect();
    this.strip = new Strip($("#strip"), this);
    this.strip.zoom = zoom;
    $("#back").onclick = () => { $("#app").dataset.view = "list"; };
    $(".cite", head).onclick = () => copy(s.session_id, "Session ID");
    if (resume) $(".resume", head).onclick = () => copy(`${s.cwd ? `cd ${quote(s.cwd)} && ` : ""}${resume}`, `Command for ${s.host}`);
    $(".project", head).onclick = () => { filter({ project: s.project }); if (innerWidth <= 860) $("#app").dataset.view = "list"; };
  }
  /* Built once and updated in place, so a redraw never swallows a click. */
  mountBar() {
    const bar = $(".bar");
    bar.innerHTML = `<div class="seg" role="group" aria-label="View">${[["read", "Conversation"], ["all", "All steps"], ["calls", "Calls"]].map(([id, l]) => `<button data-mode="${id}">${l}</button>`).join("")}</div>
      <span class="here clip"></span><button class="btn unzoom" hidden>Show whole timeline</button>
      <button class="btn icon bare prev" title="Previous prompt (k)" aria-label="Previous prompt">${icon("up")}</button>
      <button class="btn icon bare next" title="Next prompt (j)" aria-label="Next prompt">${icon("down")}</button>`;
    $$("[data-mode]", bar).forEach((b) => { b.onclick = () => this.setMode(b.dataset.mode); });
    $(".prev", bar).onclick = () => this.step(-1);
    $(".next", bar).onclick = () => this.step(1);
    $(".unzoom", bar).onclick = () => this.strip.reset();
  }
  drawBar() {
    const t = this.m.turns[this.at];
    const asks = this.m.turns.filter((x) => x.ask);
    const k = asks.indexOf(t) + 1;
    $$(".bar [data-mode]").forEach((b) => b.setAttribute("aria-pressed", String(b.dataset.mode === this.mode)));
    $(".bar .here").innerHTML = k ? `Prompt ${k} of ${asks.length}: <b>${esc(t.ask.text.slice(0, 200))}</b>` : "";
    $(".unzoom").hidden = this.strip.zoom[0] === 0 && this.strip.zoom[1] === 1;
  }
  setMode(mode) {
    const seq = this.m.turns[this.at]?.seq;
    this.mode = mode;
    this.drawBody();
    if (mode !== "calls" && this.at > 0) this.go(seq, false);
    else this.scroller.scrollTop = 0;
    this.drawBar();
  }
  brief() {
    const { session: s } = this.d;
    if (!s.summary) return "";
    const long = s.summary.length > 330;
    return `<div class="brief"><p class="${long && !this.wide ? "short" : ""}">${inline(s.summary)}</p>${long ? `<button data-brief>${this.wide ? "Show less" : "Show the whole summary"}</button>` : ""}</div>`;
  }
  drawBody() {
    if (this.mode === "calls") {
      this.scroller.innerHTML = this.calls();
      return;
    }
    if (!this.d.items.length) {
      this.scroller.innerHTML = `${this.brief()}<p class="empty">This session holds only harness records: ${n(this.d.hidden, "hidden event")}, no prompts, replies or tool calls.</p>`;
      return;
    }
    this.scroller.innerHTML = `<div class="top">${this.brief()}</div>${this.m.turns.map((t, i) => this.turn(t, i)).join("")}`;
    this.marks = this.m.turns.map((t) => this.mark(t));
  }
  mark(t) { return `${t.items.length}:${t.items.at(-1)?.seq}:${t.items.filter((i) => i.result).length}:${t.items.map((i) => i.child ? i.child.session_id + i.child.event_count : "").join("")}:${this.mode}`; }
  /* Rebuild only the turns that changed, so reading position and focus hold. */
  update(d) {
    const pinned = this.nearEnd();
    const was = this.brief();
    this.set(d);
    this.drawHead();
    if (this.mode === "calls" || !this.marks) {
      const top = this.scroller.scrollTop;
      this.drawBody();
      this.scroller.scrollTop = top;
    } else {
      const brief = this.brief();
      if (brief !== was) $(".top", this.scroller).innerHTML = brief;
      this.m.turns.forEach((t, i) => {
        const mark = this.mark(t);
        if (this.marks[i] === mark) return;
        const old = $(`[data-turn="${i}"]`, this.scroller);
        if (old) old.outerHTML = this.turn(t, i);
        else this.scroller.insertAdjacentHTML("beforeend", this.turn(t, i));
        this.marks[i] = mark;
        for (const it of t.items) if (this.openSteps.has(it.seq)) this.fill(it);
      });
    }
    this.drawRail();
    if (pinned && this.mode !== "calls") this.bottom();
    this.track(true);
  }
  when(it) { return `<button class="when" data-cite="${it.seq}" title="${full.format(it.ts)}. Copy a link to event ${it.seq}">${clock.format(it.ts)}</button>`; }
  text(it, html) { return html + (it.more ? `<button class="more" data-more="${it.seq}">Show the rest</button>` : ""); }
  ask(it) {
    const long = !this.openSteps.has(it.seq) && (it.text.length > 1400 || it.text.split("\n").length > 16);
    return `<div class="prose${long ? " long" : ""}">${this.text(it, markdown(it.text))}</div>${long ? `<button class="more" data-ask="${it.seq}">Show the whole prompt</button>` : ""}`;
  }
  turn(t, i) {
    let html = `<section class="turn" data-turn="${i}">`;
    if (t.ask) html += `<div class="ask" data-seq="${t.ask.seq}">${this.when(t.ask)}${t.ask.label ? `<div class="from">${esc(t.ask.label)}</div>` : ""}${this.ask(t.ask)}</div>`;
    let run = [];
    const flush = () => { if (run.length) html += this.group(run); run = []; };
    for (const it of t.items) {
      if (it.kind === "assistant") {
        flush();
        html += `<div class="say" data-seq="${it.seq}">${this.when(it)}<div class="prose">${this.text(it, markdown(it.text))}</div></div>`;
      } else if (it.kind === "error") {
        flush();
        html += `<div class="alert" role="note" data-seq="${it.seq}">${esc(it.text)}</div>`;
      } else if (it.kind === "compaction") {
        flush();
        html += `<div class="cut" data-seq="${it.seq}">Context summarized at ${clock.format(it.ts)}</div>`;
      } else run.push(it);
    }
    flush();
    return `${html}</section>`;
  }
  group(run) {
    const id = run[0].seq;
    if (run.length <= 3) return `<div class="work">${run.map((i) => this.stepRow(i)).join("")}</div>`;
    const open = this.mode === "all" || this.openGroups.has(id);
    const tools = run.filter((i) => i.kind === "tool");
    const names = new Map();
    for (const t of tools) names.set(short(t.label), (names.get(short(t.label)) || 0) + 1);
    const top = [...names].sort((a, b) => b[1] - a[1]);
    const what = top.slice(0, 4).map(([k, c]) => (c > 1 ? `${esc(k)} ×${c}` : esc(k))).join(", ") + (top.length > 4 ? ` and ${top.length - 4} more` : "");
    const failed = tools.filter((t) => t.failed).length;
    const span = Math.max(...run.map((i) => i.end || i.ts)) - run[0].ts + (run[0].kind === "tool" ? 0 : run[0].took || 0);
    // Folded groups still show what went wrong and what was slow.
    const shown = open ? run : run.filter((i) => i.failed || i.running || this.openSteps.has(i.seq) || (i.kind === "tool" && i.took >= 60000));
    return `<div class="work" data-group="${id}"><button class="sum" aria-expanded="${open}">${icon("chevron")}<span class="clip">${tools.length ? `${n(tools.length, "call")}: ${what}` : n(run.length, "step")}</span>
      ${failed ? `<span class="bad">${nf.format(failed)} failed</span>` : ""}<span class="faint num" style="margin-left:auto">${dur(span)}</span></button>${shown.map((i) => this.stepRow(i)).join("")}</div>`;
  }
  stepRow(it) {
    const open = this.openSteps.has(it.seq);
    const kind = it.child || SPAWNS.test(it.label) ? "sub" : it.kind === "thinking" ? "think" : it.kind;
    const name = it.kind === "thinking" ? "Thought" : it.kind === "note" ? "Note" : short(it.label);
    const arg = it.kind === "note" ? it.label : it.text;
    const time = it.running ? '<span class="live"></span> running' : it.took == null ? "" : dur(it.took);
    return `<div class="step ${kind}" data-seq="${it.seq}"><button aria-expanded="${open}" data-step="${it.seq}">${icon("chevron")}<span class="name clip" title="${esc(it.label)}">${esc(name)}</span>
      <span class="arg clip">${esc(arg.slice(0, 260))}</span><span class="dur${it.kind === "tool" && it.took >= 60000 ? " long" : ""}">${it.failed ? '<span class="bad">failed</span>' : ""}${time}</span></button>${open ? `<div class="detail">${it.html || '<div class="sk"></div>'}</div>` : ""}</div>`;
  }
  calls() {
    const by = {
      took: (a, b) => (b.took ?? -1) - (a.took ?? -1),
      ts: (a, b) => a.ts - b.ts,
      label: (a, b) => a.label.localeCompare(b.label) || b.took - a.took,
      failed: (a, b) => (b.failed || 0) - (a.failed || 0) || b.took - a.took,
    };
    const rows = [...this.m.tools].sort(by[this.sort]);
    const th = (key, label, r = "") => `<th class="${r}"${this.sort === key ? ' aria-sort="descending"' : ""}><button data-sort="${key}">${label}</button></th>`;
    if (!rows.length) return '<p class="empty">No tool ran in this session.</p>';
    return `<table class="calls"><thead><tr>${th("ts", "Time")}${th("label", "Tool")}<th>Input</th>${th("failed", "Result")}${th("took", "Duration", "r")}</tr></thead><tbody>
      ${rows.slice(0, 1000).map((t) => `<tr data-go="${t.seq}"><td class="num faint">${clock.format(t.ts)}</td><td>${esc(short(t.label))}</td><td class="arg clip">${esc(t.text)}</td>
        <td>${t.failed ? '<span class="bad">Failed</span>' : t.result ? "" : '<span class="faint">None saved</span>'}</td><td class="r">${t.took == null ? "–" : dur(t.took)}</td></tr>`).join("")}</tbody></table>
      ${rows.length > 1000 ? `<p class="faint">Showing the first 1,000 of ${nf.format(rows.length)} calls.</p>` : ""}`;
  }
  drawRail() {
    const chapters = this.d.episodes.filter((e, i, all) => e.topic && e.topic !== all[i - 1]?.topic);
    const asks = this.m.turns.filter((t) => t.ask);
    const body = $(".body");
    body.classList.toggle("railed", chapters.length + asks.length > 2);
    const rows = [
      ...chapters.map((c) => ({ seq: c.from_seq, html: `<button class="chapter" data-go="${c.from_seq}" title="${esc(c.summary.slice(0, 500))}">${inline(c.topic)}</button>`, o: 0 })),
      ...asks.map((t) => ({ seq: t.seq, html: `<button class="ask-link" data-go="${t.seq}" data-ask="${t.seq}">${esc(t.ask.text.slice(0, 140))}</button>`, o: 1 })),
    ].sort((a, b) => a.seq - b.seq || a.o - b.o);
    const rail = $(".rail");
    rail.innerHTML = `<h2>${chapters.length ? "Chapters and prompts" : "Prompts"}</h2>${rows.map((r) => r.html).join("")}`;
    rail.onclick = (e) => { const b = e.target.closest("[data-go]"); if (b) this.go(Number(b.dataset.go)); };
  }
  /* Keep the toolbar, outline and timeline on the prompt being read. */
  track(force) {
    if (this.closed) return; // a late frame must not draw over the next session
    $(".jump").hidden = this.nearEnd() || this.mode === "calls" || !isLive(this.d.session);
    let at = this.at;
    if (this.mode !== "calls") {
      const y = this.scroller.scrollTop + 90;
      at = 0;
      for (const s of $$("[data-turn]", this.scroller)) {
        if (s.offsetTop > y) break;
        at = Number(s.dataset.turn);
      }
    }
    if (at === this.at && !force) return;
    this.at = at;
    this.drawBar();
    this.strip.draw();
    $(".rail [aria-current]")?.removeAttribute("aria-current");
    const b = $(`.rail [data-ask="${this.m.turns[at]?.seq}"]`);
    b?.setAttribute("aria-current", "true");
    b?.scrollIntoView({ block: "nearest" });
  }
  nearEnd() { const s = this.scroller; return s.scrollTop + s.clientHeight * 1.6 > s.scrollHeight; }
  bottom() {
    const last = this.d.items.at(-1);
    this.scroller.scrollTop = this.scroller.scrollHeight;
    const el = last && $(`[data-turn="${this.m.turns.length - 1}"]`, this.scroller);
    if (el) this.scroller.scrollTop = el.offsetTop + el.offsetHeight - this.scroller.clientHeight + 40;
  }
  step(by) {
    if (this.mode === "calls") return this.setMode("read");
    const el = $(`[data-turn="${Math.max(0, Math.min(this.m.turns.length - 1, this.at + by))}"]`, this.scroller);
    if (el) this.scroller.scrollTop = Math.max(0, el.offsetTop - 8);
  }
  go(seq, flash = true) {
    // Hidden harness records and duplicates resolve to the item before them.
    const it = this.bySeq.get(seq) || this.d.items.findLast((i) => i.seq <= seq) || this.d.items[0];
    if (!it) return;
    if (this.mode === "calls") { this.mode = "read"; this.drawBody(); this.drawBar(); }
    const i = this.m.turns.findIndex((t) => t.ask === it || t.items.includes(it));
    const isStep = ["tool", "thinking", "note"].includes(it.kind);
    if (isStep && flash) {
      this.openSteps.add(it.seq);
      $(`[data-turn="${i}"]`, this.scroller).outerHTML = this.turn(this.m.turns[i], i);
      for (const x of this.m.turns[i].items) if (this.openSteps.has(x.seq)) this.fill(x);
    }
    const place = () => {
      const el = $(`[data-seq="${it.seq}"]`, this.scroller) || $(`[data-turn="${i}"]`, this.scroller);
      if (!el) return null;
      const box = this.scroller.getBoundingClientRect();
      this.scroller.scrollTop += el.getBoundingClientRect().top - box.top - (it.kind === "user" ? 16 : box.height * 0.22);
      return el;
    };
    place();
    // Off-screen turns have estimated heights until they are laid out.
    requestAnimationFrame(() => {
      const el = place();
      if (el && flash) { el.classList.remove("hit"); void el.offsetWidth; el.classList.add("hit"); }
      this.track();
    });
  }
  async click(e) {
    const hit = (s) => e.target.closest(s);
    let b;
    if ((b = hit("[data-cite]"))) return copy(`${location.origin}${location.pathname}${link(this.id, b.dataset.cite)}`, `Link to event ${b.dataset.cite}`);
    if ((b = hit("[data-brief]"))) { this.wide = !this.wide; $(".top", this.scroller).innerHTML = this.brief(); return; }
    if ((b = hit("[data-ask]"))) {
      this.openSteps.add(Number(b.dataset.ask));
      b.previousElementSibling.classList.remove("long");
      b.remove();
      return;
    }
    if ((b = hit("[data-copy]"))) return copy($("pre, dl", b.closest(".part")).innerText, "Text");
    if ((b = hit("[data-sort]"))) { this.sort = b.dataset.sort; return this.drawBody(); }
    if ((b = hit("tr[data-go]"))) return this.go(Number(b.dataset.go));
    if ((b = hit("[data-more]"))) {
      const it = this.bySeq.get(Number(b.dataset.more));
      b.textContent = "Loading…";
      try {
        const r = await readEvent(this.id, it.seq);
        it.text = r.text.replace(/<system-reminder>[\s\S]*?<\/system-reminder>/g, "").trim();
        it.more = false;
        b.parentElement.innerHTML = markdown(it.text);
      } catch (err) { b.textContent = `Did not load: ${err.message}. Try again`; }
      return;
    }
    if ((b = hit(".sum"))) {
      const box = b.closest(".work");
      const id = Number(box.dataset.group);
      if (this.mode === "all") return;
      if (!this.openGroups.delete(id)) this.openGroups.add(id);
      const it = this.bySeq.get(id);
      const t = this.m.turns.find((x) => x.items.includes(it));
      const from = t.items.indexOf(it);
      let to = from;
      while (to < t.items.length && ["tool", "thinking", "note"].includes(t.items[to].kind)) to++;
      box.outerHTML = this.group(t.items.slice(from, to));
      $(`[data-group="${id}"] .sum`, this.scroller)?.focus({ preventScroll: true });
      return;
    }
    if ((b = hit("[data-step]"))) {
      const it = this.bySeq.get(Number(b.dataset.step));
      if (!this.openSteps.delete(it.seq)) this.openSteps.add(it.seq);
      const row = b.closest(".step");
      row.outerHTML = this.stepRow(it);
      $(`[data-step="${it.seq}"]`, this.scroller)?.focus({ preventScroll: true });
      if (this.openSteps.has(it.seq)) this.fill(it);
    }
  }
  async fill(it) {
    const put = () => { const el = $(`.step[data-seq="${it.seq}"] .detail`, this.scroller); if (el) el.innerHTML = it.html; };
    if (it.html && it.filled === it.result) return put();
    try {
      if (it.kind !== "tool") it.html = `<div class="prose">${markdown(it.more ? (await readEvent(this.id, it.seq)).text : it.text)}</div>`;
      else {
        const [call, results] = await Promise.all([readEvent(this.id, it.seq), Promise.all(it.result ? [it.result, ...(it.rest || [])].map((seq) => readEvent(this.id, seq)) : [])]);
        const child = it.child ? `<a href="${link(it.child.session_id)}">Open this subagent's session</a>` : "";
        it.html = child + callHtml(it, call.text) + (results.length ? results.map(outputHtml).join("") : `<p class="faint">${it.running ? "Still running." : "The harness saved no result for this call."}</p>`);
      }
      it.filled = it.result;
    } catch (e) {
      it.html = `<p class="bad">This call did not load. ${esc(e.message)}. Close it and open it again to retry.</p>`;
      it.filled = NaN;
    }
    put();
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
  const scope = [list.agent, list.host, list.project].filter(Boolean).join(", ");
  box.innerHTML = `<div class="q">${icon("search")}<input type="text" placeholder="${scope ? `Search ${esc(scope)}` : "Search prompts, replies, commands and output"}" aria-label="Search" autocomplete="off" spellcheck="false" value="${esc(q)}"><kbd>esc</kbd></div>
    <div class="hits"><p class="empty">Words match anywhere in an event. Put "quotes" around an exact phrase.</p></div>`;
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
    if (text.length < 2) return;
    abort = new AbortController();
    try {
      const r = await get("find", { q: text, agent: list.agent, host: list.host, project: list.project }, abort.signal);
      const snip = (s) => esc(s).replace(/\u0001/g, "<mark>").replace(/\u0002/g, "</mark>");
      const meta = (h) => `<span class="faint">${agentTag(h.agent)} ${esc(h.project)}, ${ago(h.ts_ms || h.last_event_at)}</span>`;
      const kind = (h) => ({ user_message: "Prompt", assistant_message: "Reply", tool_call: h.tool_name || "Call", tool_result: "Output" })[h.event_type] || h.event_type;
      hits.innerHTML = (r.sessions.length ? `<h3>Sessions</h3>${r.sessions.map((h) => `<a href="${link(h.session_id)}"><div class="top"><b class="clip">${esc(titleOf(h))}</b>${meta(h)}</div><div class="snip">${snip(h.snippet)}</div></a>`).join("")}` : "")
        + (r.events.length ? `<h3>Moments</h3>${r.events.map((h) => `<a href="${link(h.session_id, h.seq)}"><div class="top"><b class="clip">${esc(titleOf(h))}</b><span class="faint">${esc(kind(h))}</span>${meta(h)}</div><div class="snip">${snip(h.snippet)}</div></a>`).join("")}` : "")
        || `<p class="empty">Nothing matches “${esc(text)}”${scope ? ` in ${esc(scope)}. Clear the filters to search everything` : ". Try fewer words"}.</p>`;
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
  tip();
  $("#app").dataset.view = "main";
  if (id && id === route.id && current) { if (seq) current.go(seq); return; }
  route = { id };
  if (current) {
    current.closed = true;
    current.strip.ro.disconnect();
  }
  current = null;
  drawList();
  if (!id) {
    document.title = "Agent Lake · Bitter Memory";
    await fleet();
    if (path === "search") palette(q.get("q") || "");
    return;
  }
  $("main").innerHTML = `<div class="page">${'<div class="sk"></div>'.repeat(12)}</div>`;
  try {
    const d = await get("session", { id });
    if (route.id !== id) return;
    d.session.count = d.session.event_count;
    current = new SessionView(id, d, seq);
    document.title = `${titleOf(d.session)} · Agent Lake`;
    const a = $('.row[aria-current="page"]');
    a?.scrollIntoView({ block: "nearest" });
  } catch (e) {
    if (route.id === id) failure(e, () => { route = {}; open(); });
  }
}
async function poll() {
  for (let i = 1; ; i++) {
    await sleep(5000);
    if (document.hidden || !token || !$("#list")) continue;
    const view = current;
    if (view && (isLive(view.d.session) || i % 6 === 0)) {
      try {
        const d = await get("session", { id: view.id, known: view.d.version });
        if (view === current && !d.unchanged && !view.strip.drag) view.update(d);
      } catch { /* the next poll retries */ }
    }
    if (i % 2 === 0 && !list.busy) loadList();
    if (i % 12 === 0 && !route.id && hours < 100) fleet(true);
  }
}
async function start() {
  shell();
  loadList();
  open();
  if (location.hash.startsWith("#/session/")) {
    // The fleet page brings its own sources. A direct link needs them for the filters.
    const f = await get("fleet", { hours: 1 }).catch(() => null);
    if (f) { list.sources = f.sources; drawFilters(); }
  } else drawFilters();
}
addEventListener("hashchange", open);
// On a phone, a link to the session already open changes no hash but must leave the list.
addEventListener("click", (e) => {
  if (e.defaultPrevented) return; // the subagent toggle sits inside the row's link
  const a = e.target.closest?.("a[href^='#/session/']");
  if (a && a.getAttribute("href") === location.hash) $("#app").dataset.view = "main";
});
addEventListener("keydown", (e) => {
  if (e.key === "k" && (e.metaKey || e.ctrlKey)) { e.preventDefault(); return palette(); }
  if (e.metaKey || e.ctrlKey || e.altKey || /^(INPUT|TEXTAREA|SELECT)$/.test(e.target.tagName) || $("#palette").open || !token) return;
  if (e.key === "/") { e.preventDefault(); palette(); }
  if (e.key === "j") current?.step(1);
  if (e.key === "k") current?.step(-1);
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
