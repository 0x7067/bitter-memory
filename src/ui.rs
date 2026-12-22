//! Read models for the web UI. L2 stays verbatim. These views pair tool calls
//! with results, drop hook/transcript duplicates and keep harness text apart
//! from what people typed.
use crate::{
    db::{objects, Db},
    models::now,
};
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{hash_map::DefaultHasher, HashMap, VecDeque},
    hash::{Hash, Hasher},
    sync::{LazyLock, Mutex},
};

const PARENT: &str = "json_extract(metadata_json,'$.parent_session_id')";
/// A hook and a transcript report the same event moments apart.
const DUPLICATE_MS: i64 = 60_000;
const MESSAGE_CHARS: usize = 6000;
/// Shorter sessions without a typed prompt are harness probes.
const PROBE_EVENTS: i64 = 40;
const PREVIEW_CHARS: usize = 200;

fn clip(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}
fn one_line(s: &str, max: usize) -> String {
    let mut out = String::new();
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.len() > max * 4 {
            break;
        }
    }
    clip(&out, max)
}

/// Remove every `<tag …>…</tag>` block. An unclosed block runs to the end.
fn strip_blocks(text: &str, tag: &str) -> String {
    let (open, close) = (format!("<{tag}"), format!("</{tag}>"));
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        let after = &rest[start + open.len()..];
        if !after.starts_with(['>', ' ']) {
            out.push_str(&rest[..start + open.len()]);
            rest = after;
            continue;
        }
        out.push_str(&rest[..start]);
        rest = after
            .find(&close)
            .map_or("", |end| &after[end + close.len()..]);
    }
    out.push_str(rest);
    out
}

#[derive(Debug, PartialEq)]
enum Prompt {
    Typed(String),
    /// A prompt that another agent or an automation wrote.
    Relayed(&'static str, String),
    /// Text the harness injected as a user turn, with a short label.
    Injected(&'static str, String),
    Empty,
}
/// Harnesses put these blocks around or in place of a typed prompt.
const WRAPPERS: &[&str] = &[
    "system-reminder",
    "system_instructions",
    "recommended_plugins",
    "codex_internal_context",
    "environment_context",
    "user_instructions",
    "ADDITIONAL_METADATA",
];
fn classify_prompt(raw: &str) -> Prompt {
    let mut text = raw.to_owned();
    for tag in WRAPPERS {
        if text.contains(tag) {
            text = strip_blocks(&text, tag);
        }
    }
    let mut text = text.trim();
    if let Some(inner) = text.strip_prefix("<USER_REQUEST>") {
        text = inner.split("</USER_REQUEST>").next().unwrap_or("").trim();
    }
    if text.is_empty() {
        return Prompt::Empty;
    }
    for (prefix, label) in [
        ("[bb message from", "From another agent"),
        ("[bb automation", "From an automation"),
    ] {
        if text.starts_with(prefix) {
            let body = text.split_once(']').map_or(text, |(_, body)| body);
            return Prompt::Relayed(label, body.trim().to_owned());
        }
    }
    const MARKERS: &[(&str, &str)] = &[
        ("<task-notification", "Background task finished"),
        ("[bb system]", "BB system message"),
        (
            "Another Claude session sent a message",
            "Message from another agent",
        ),
        ("<agent-message", "Message from another agent"),
        ("<teammate-message", "Message from another agent"),
        ("# AGENTS.md instructions", "Project instructions"),
        ("<hook_prompt", "Hook message"),
        ("Stop hook feedback:", "Hook message"),
        ("[SYSTEM NOTIFICATION", "Background task finished"),
        ("<local-command", "Local command"),
        ("<command-", "Slash command"),
        ("<turn_aborted", "Turn interrupted"),
        ("[Request interrupted", "Turn interrupted"),
        ("[Image:", "Image attached"),
        ("Base directory for this skill:", "Skill loaded"),
        ("<bitter-memory-l0", "Memory context"),
        ("Tool loaded.", "Tools loaded"),
        (
            "The user sent a new message while you were working",
            "Prompt delivered mid-turn",
        ),
    ];
    for (prefix, label) in MARKERS {
        if text.starts_with(prefix) {
            return Prompt::Injected(label, text.to_owned());
        }
    }
    Prompt::Typed(text.to_owned())
}

/// Find the string after an unescaped `"key":"` in raw JSON. Quoted transcript
/// text escapes its quotes, so it can never match.
fn raw_field<'a>(raw: &'a str, key: &str) -> Vec<&'a str> {
    let needle = format!("\"{key}\":\"");
    raw.match_indices(&needle)
        .filter_map(|(i, _)| {
            let rest = &raw[i + needle.len()..];
            rest.find('"').map(|end| &rest[..end])
        })
        .filter(|s| !s.is_empty())
        .collect()
}
fn call_ids(raw: &str) -> Vec<String> {
    for key in ["tool_use_id", "call_id", "toolCallId", "callID"] {
        let mut ids: Vec<String> = raw_field(raw, key).into_iter().map(str::to_owned).collect();
        ids.dedup();
        if !ids.is_empty() {
            return ids;
        }
    }
    vec![]
}

/// Tool arguments sit under a different key in each harness. Codex encodes
/// them as a string.
fn arguments(call: &Value) -> Value {
    for key in ["input", "arguments", "args", "parameters"] {
        match &call[key] {
            Value::Null => {}
            Value::String(s) => {
                return serde_json::from_str::<Value>(s)
                    .ok()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({ "input": s }))
            }
            v => return v.clone(),
        }
    }
    call.clone()
}
fn headline(args: &Value) -> String {
    const KEYS: &[&str] = &[
        "command",
        "cmd",
        "CommandLine",
        "file_path",
        "filePath",
        "path",
        "Path",
        "TargetFile",
        "pattern",
        "query",
        "url",
        "skill",
        "sql",
        "code",
        "task_name",
        "description",
        "prompt",
        "message",
        "input",
        "session_id",
    ];
    for key in KEYS {
        match &args[*key] {
            Value::String(s) if !s.trim().is_empty() => return one_line(s, PREVIEW_CHARS),
            Value::Array(parts) if !parts.is_empty() => {
                let words: Vec<_> = parts.iter().filter_map(Value::as_str).collect();
                if !words.is_empty() {
                    return one_line(&words.join(" "), PREVIEW_CHARS);
                }
            }
            _ => {}
        }
    }
    match args.as_object() {
        Some(o) if o.is_empty() => String::new(),
        _ => one_line(&args.to_string(), PREVIEW_CHARS),
    }
}
/// Tool output is plain text or a JSON list of text parts.
fn output_text(raw: &str) -> String {
    if raw.starts_with('[') {
        if let Ok(Value::Array(parts)) = serde_json::from_str::<Value>(raw) {
            let texts: Vec<_> = parts.iter().filter_map(|p| p["text"].as_str()).collect();
            if !texts.is_empty() {
                return texts.join("");
            }
        }
    }
    raw.to_owned()
}
fn failed(output: &str, metadata: &str) -> bool {
    if metadata.contains("\"is_error\":true") || metadata.contains("\"isError\":true") {
        return true;
    }
    // Harnesses that only print a status put it on the first lines.
    let head: String = output.trim_start().chars().take(160).collect();
    head.starts_with("Script failed")
        || ["Exit code ", "Exit code: ", "exited with code "]
            .iter()
            .filter_map(|p| head.split_once(p))
            .any(|(_, code)| code.starts_with(|c: char| c == '-' || ('1'..='9').contains(&c)))
}

#[derive(Serialize, Default, Debug)]
pub struct Item {
    /// L2 sequence number: the citation for this item.
    seq: i64,
    ts: i64,
    kind: &'static str,
    text: String,
    /// More text exists than was sent. Read it with sessions_read.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    more: bool,
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    out: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    failed: bool,
}

struct Row {
    seq: i64,
    ts: i64,
    kind: String,
    tool: String,
    content: String,
    metadata: String,
}

#[derive(Default)]
struct Outline {
    items: Vec<Item>,
    hidden: usize,
    seen: HashMap<u64, i64>,
    calls: HashMap<String, usize>,
    /// Calls still waiting for a result, oldest first.
    open: VecDeque<usize>,
    /// Result IDs from a record whose remaining parts carry no metadata.
    spare_ids: VecDeque<String>,
}
impl Outline {
    fn repeated(&mut self, kind: &str, text: &str, ts: i64) -> bool {
        let mut h = DefaultHasher::new();
        (kind, text.trim()).hash(&mut h);
        self.seen
            .insert(h.finish(), ts)
            .is_some_and(|last| (ts - last).abs() < DUPLICATE_MS)
    }
    fn message(&mut self, r: &Row, kind: &'static str, label: &str, text: &str) {
        if text.trim().is_empty() || self.repeated(kind, text, r.ts) {
            self.hidden += 1;
            return;
        }
        let more = text.chars().nth(MESSAGE_CHARS).is_some();
        self.items.push(Item {
            seq: r.seq,
            ts: r.ts,
            kind,
            text: clip(text.trim(), MESSAGE_CHARS),
            more,
            label: label.into(),
            ..Item::default()
        });
    }
    fn call(&mut self, r: &Row) {
        let call = serde_json::from_str(&r.content).unwrap_or_else(|_| json!({"input":r.content}));
        let id = ["call_id", "id"]
            .iter()
            .find_map(|k| call[*k].as_str())
            .map(str::to_owned)
            .or_else(|| call_ids(&r.metadata).into_iter().next())
            .unwrap_or_default();
        // OpenCode saves one call as it starts, runs and completes.
        let repeated = if id.is_empty() {
            self.repeated("tool", &format!("{}{}", r.tool, r.content), r.ts)
        } else {
            self.calls.contains_key(&id)
        };
        if repeated {
            self.hidden += 1;
            return;
        }
        let args = arguments(&call);
        if !id.is_empty() {
            self.calls.insert(id, self.items.len());
        }
        self.open.push_back(self.items.len());
        let name = if r.tool.is_empty() {
            call["name"].as_str().unwrap_or("tool")
        } else {
            &r.tool
        };
        self.items.push(Item {
            seq: r.seq,
            ts: r.ts,
            kind: "tool",
            label: name.into(),
            text: headline(&args),
            ..Item::default()
        });
    }
    fn result(&mut self, r: &Row) {
        let mut ids: VecDeque<_> = call_ids(&r.metadata).into();
        let id = if ids.is_empty() {
            self.spare_ids.pop_front()
        } else {
            let first = ids.pop_front();
            self.spare_ids = ids;
            first
        };
        let known = id.and_then(|id| self.calls.get(&id).copied());
        let index = known.or_else(|| self.open.front().copied());
        let Some(index) = index else {
            self.hidden += 1;
            return;
        };
        self.open.retain(|i| *i != index);
        let text = output_text(&r.content);
        let item = &mut self.items[index];
        item.end = Some(r.ts.max(item.ts));
        item.result = Some(r.seq);
        item.failed = failed(&text, &r.metadata);
        // Codex prefixes script output with its own status lines.
        let body = text
            .strip_prefix("Script ")
            .and_then(|t| t.split_once("Output:\n"))
            .map_or(text.as_str(), |(_, body)| body);
        item.out = one_line(body, PREVIEW_CHARS);
    }
    fn push(&mut self, r: Row) {
        match r.kind.as_str() {
            "user_message" => match classify_prompt(&r.content) {
                Prompt::Typed(text) => self.message(&r, "user", "", &text),
                Prompt::Relayed(label, text) => self.message(&r, "user", label, &text),
                Prompt::Injected(label, text) => self.message(&r, "note", label, &text),
                Prompt::Empty => self.hidden += 1,
            },
            "assistant_message" => {
                if r.content.starts_with("{\"") {
                    if let Ok(v) = serde_json::from_str::<Value>(&r.content) {
                        if v["thinking"].is_string() || v["signature"].is_string() {
                            let text = v["thinking"].as_str().unwrap_or("").to_owned();
                            return self.message(&r, "thinking", "", &text);
                        }
                    }
                }
                let text = r.content.clone();
                self.message(&r, "assistant", "", &text)
            }
            "tool_call" => self.call(&r),
            "tool_result" => self.result(&r),
            // Stop hooks repeat the last assistant message.
            "outcome" if r.content.contains("\"hook_event_name\"") => self.hidden += 1,
            "outcome" => {
                let text = r.content.clone();
                self.message(&r, "note", "Outcome", &text)
            }
            "error" => {
                let text = r.content.clone();
                self.message(&r, "error", "", &text)
            }
            "compaction" => {
                let text = if r.content.starts_with('{') {
                    "The context was summarized to free space."
                } else {
                    &r.content
                };
                self.message(&r, "compaction", "", text)
            }
            _ => self.hidden += 1,
        }
    }
    fn finish(mut self) -> (Vec<Item>, usize) {
        self.items.sort_by_key(|i| i.ts);
        (self.items, self.hidden)
    }
}

fn outline(c: &Connection, id: &str) -> Result<(Vec<Item>, usize)> {
    // Harness notes are the bulk of a session and never render, so skip their text.
    let mut st = c.prepare_cached(
        "SELECT seq,ts_ms,event_type,tool_name,
            CASE WHEN event_type='system_note' THEN '' ELSE content END,
            CASE WHEN event_type IN ('tool_call','tool_result') THEN metadata_json ELSE '' END
         FROM events WHERE session_id=? ORDER BY seq",
    )?;
    let mut rows = st.query([id])?;
    let mut out = Outline::default();
    while let Some(r) = rows.next()? {
        out.push(Row {
            seq: r.get(0)?,
            ts: r.get(1)?,
            kind: r.get(2)?,
            tool: r.get(3)?,
            content: r.get(4)?,
            metadata: r.get(5)?,
        });
    }
    Ok(out.finish())
}

/// Titles only change as a session grows, so remember them by event count.
static TITLES: LazyLock<Mutex<HashMap<String, (i64, String)>>> = LazyLock::new(Mutex::default);
fn title(c: &Connection, id: &str, stored: &str, events: i64) -> Result<String> {
    if !stored.trim().is_empty() {
        return Ok(one_line(stored, 140));
    }
    if let Some((n, t)) = TITLES.lock().unwrap().get(id) {
        // A title from the first prompt is final; a generated one may improve.
        if *n == events || (*n > 400 && events - n < 200) {
            return Ok(t.clone());
        }
    }
    let generated: Option<String> = c
        .prepare_cached(
            "SELECT json_extract(content,'$.aiTitle') FROM events
             WHERE session_id=?1 AND seq>?2-200 AND event_type='system_note'
             AND content GLOB '{\"aiTitle\"*' ORDER BY seq DESC LIMIT 1",
        )?
        .query_row(params![id, events], |r| r.get(0))
        .optional()?
        .flatten();
    let title = match generated {
        Some(t) => t,
        None => {
            let mut st = c.prepare_cached(
                "SELECT substr(content,1,4000) FROM events
                 WHERE session_id=? AND event_type='user_message' ORDER BY ts_ms,seq LIMIT 12",
            )?;
            let mut rows = st.query([id])?;
            let mut found = String::new();
            while let Some(r) = rows.next()? {
                match classify_prompt(&r.get::<_, String>(0)?) {
                    Prompt::Typed(t) => {
                        found = one_line(&t, 140);
                        break;
                    }
                    // Without a typed prompt, name the session by its relayed task.
                    Prompt::Relayed(_, t) if found.is_empty() => found = one_line(&t, 140),
                    _ => {}
                }
            }
            found
        }
    };
    let mut cache = TITLES.lock().unwrap();
    if cache.len() > 20_000 {
        cache.clear();
    }
    cache.insert(id.into(), (events, title.clone()));
    Ok(title)
}
fn add_titles(c: &Connection, rows: &mut [Value]) -> Result<()> {
    for row in rows {
        let id = row["session_id"].as_str().unwrap_or("").to_owned();
        let stored = row["title"].as_str().unwrap_or("").to_owned();
        let events = row["event_count"].as_i64().unwrap_or(0);
        row["title"] = json!(title(c, &id, &stored, events)?);
    }
    Ok(())
}

/// Name subagents after the call that started them. A forked Codex thread
/// inherits its parent's prompts, so its own first prompt says nothing.
fn name_children(c: &Connection, parent: &str, rows: &mut [Value]) -> Result<()> {
    let mut calls = vec![];
    let mut st = c.prepare_cached(
        "SELECT ts_ms,content FROM events WHERE session_id=? AND event_type='tool_call'
         AND tool_name IN ('Agent','Task','task','spawn_agent') ORDER BY ts_ms,seq",
    )?;
    let mut found = st.query([parent])?;
    while let Some(r) = found.next()? {
        let call: Value = serde_json::from_str(&r.get::<_, String>(1)?).unwrap_or_default();
        let args = arguments(&call);
        let name = args["description"].as_str().or(args["task_name"].as_str());
        calls.push((r.get::<_, i64>(0)?, name.unwrap_or("").replace('_', " ")));
    }
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by_key(|i| rows[*i]["started_at"].as_i64());
    for i in order {
        if rows[i]["source"] == "guardian_review" {
            continue;
        }
        let started = rows[i]["started_at"].as_i64().unwrap_or(0) + 3000;
        if let Some(at) = calls.iter().rposition(|(ts, _)| *ts <= started) {
            let (_, name) = calls.remove(at);
            if !name.is_empty() {
                rows[i]["title"] = json!(one_line(&name, 140));
            }
        }
    }
    Ok(())
}

#[derive(Deserialize, Default)]
pub struct Sessions {
    agent: Option<String>,
    host: Option<String>,
    project: Option<String>,
    parent: Option<String>,
    /// Include sessions nobody prompted, such as harness probes.
    all: Option<bool>,
    offset: Option<i64>,
    limit: Option<i64>,
}
fn given(v: &Option<String>) -> Option<&str> {
    v.as_deref().filter(|s| !s.is_empty())
}
pub fn sessions(db: &Db, p: Sessions) -> Result<Value> {
    let c = db.conn()?;
    let limit = p.limit.unwrap_or(60).clamp(1, 200);
    let mut rows = objects(
        &c,
        &format!(
            "WITH links AS MATERIALIZED (
                SELECT {PARENT} parent,count(*) n FROM sessions
                WHERE event_count>0 AND {PARENT} IS NOT NULL GROUP BY 1)
             SELECT s.session_id,s.host,s.agent,s.project,s.branch,s.title,s.started_at,
                s.last_event_at,s.event_count,s.turn_count,coalesce(l.n,0) children,
                json_extract(s.metadata_json,'$.thread_source') source
             FROM sessions s LEFT JOIN links l ON l.parent=s.session_id
             WHERE s.event_count>0 AND (?1 IS NULL OR s.agent=?1) AND (?2 IS NULL OR s.host=?2)
                AND (?3 IS NULL OR s.project=?3)
                AND (?7 OR ?4 IS NOT NULL
                    OR (s.turn_count>0 AND s.project<>'provider-maintenance-workspace'))
                AND CASE WHEN ?4 IS NULL THEN
                    json_extract(s.metadata_json,'$.parent_session_id') IS NULL OR NOT EXISTS(
                        SELECT 1 FROM sessions p WHERE p.event_count>0
                        AND p.session_id=json_extract(s.metadata_json,'$.parent_session_id'))
                    ELSE json_extract(s.metadata_json,'$.parent_session_id')=?4 END
             ORDER BY s.last_event_at DESC,s.session_id LIMIT ?5 OFFSET ?6"
        ),
        params![
            given(&p.agent),
            given(&p.host),
            given(&p.project),
            given(&p.parent),
            limit + 1,
            p.offset.unwrap_or(0).max(0),
            p.all.unwrap_or(false)
        ],
    )?;
    let offset = p.offset.unwrap_or(0).max(0);
    let next = (rows.len() as i64 > limit).then_some(offset + limit);
    rows.truncate(limit as usize);
    add_titles(&c, &mut rows)?;
    if let Some(parent) = given(&p.parent) {
        name_children(&c, parent, &mut rows)?;
    } else if !p.all.unwrap_or(false) {
        rows.retain(|r| r["title"] != "" || r["event_count"].as_i64() > Some(PROBE_EVENTS));
    }
    Ok(json!({"now":now(),"sessions":rows,"next":next}))
}

#[derive(Deserialize)]
pub struct Session {
    id: String,
    /// Event count the caller already has. An unchanged session returns early.
    known: Option<i64>,
}
pub fn session(db: &Db, p: Session) -> Result<Value> {
    let c = db.conn()?;
    // One snapshot, so the header and the outline agree during ingest.
    let tx = c.unchecked_transaction()?;
    let mut found = objects(
        &tx,
        &format!(
            "SELECT session_id,host,agent,project,cwd,branch,title,started_at,last_event_at,
            event_count,turn_count,summary,summary_through_seq,{PARENT} parent,
            json_extract(metadata_json,'$.thread_source') source
            FROM sessions WHERE session_id=?"
        ),
        [&p.id],
    )?;
    let count = found.first().context("session not found")?["event_count"].as_i64();
    if p.known.is_some() && p.known == count {
        return Ok(json!({"now":now(),"unchanged":true}));
    }
    add_titles(&tx, &mut found)?;
    let mut children = objects(
        &tx,
        &format!(
            "SELECT session_id,host,agent,title,started_at,last_event_at,event_count,turn_count,
            json_extract(metadata_json,'$.thread_source') source
            FROM sessions WHERE event_count>0 AND {PARENT}=? ORDER BY started_at LIMIT 200"
        ),
        [&p.id],
    )?;
    add_titles(&tx, &mut children)?;
    name_children(&tx, &p.id, &mut children)?;
    // Codex counts cached tokens as input; the other harnesses report them apart.
    let codex = found[0]["agent"] == "codex";
    let context = if codex {
        "coalesce(input_tokens,0)"
    } else {
        "coalesce(input_tokens,0)+coalesce(cache_read_tokens,0)+coalesce(cache_write_tokens,0)"
    };
    let usage = objects(
        &tx,
        &format!(
            "SELECT ts_ms ts,model,{context} context,output_tokens output,cost_usd cost
             FROM event_usage WHERE session_id=? AND coalesce(model,'')<>'<synthetic>'
             ORDER BY ts_ms"
        ),
        [&p.id],
    )?;
    let episodes = objects(
        &tx,
        "SELECT from_seq,to_seq,topic,summary FROM episodes WHERE session_id=? ORDER BY from_seq",
        [&p.id],
    )?;
    let (items, hidden) = outline(&tx, &p.id)?;
    Ok(
        json!({"now":now(),"session":found[0],"children":children,"usage":usage,
        "episodes":episodes,"items":items,"hidden":hidden}),
    )
}

#[derive(Deserialize)]
pub struct Fleet {
    pub hours: Option<i64>,
}
pub fn fleet(db: &Db, p: Fleet) -> Result<Value> {
    let c = db.conn()?;
    let hours = p.hours.unwrap_or(24).clamp(1, 24 * 7);
    let bin = hours * 3_600_000 / 144;
    let to = now();
    let from = to - hours * 3_600_000;
    let mut active = objects(
        &c,
        &format!(
            "SELECT session_id,host,agent,project,title,started_at,last_event_at,event_count,
             turn_count,{PARENT} parent FROM sessions
             WHERE last_event_at>=? AND turn_count>0 AND project<>'provider-maintenance-workspace'
             ORDER BY last_event_at DESC LIMIT 600"
        ),
        [from],
    )?;
    add_titles(&c, &mut active)?;
    active.retain(|r| {
        r["title"] != "" || !r["parent"].is_null() || r["event_count"].as_i64() > Some(PROBE_EVENTS)
    });
    let mut bins: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
    let mut st = c.prepare(
        "SELECT session_id,(ts_ms-?1)/?2,count(*) FROM events INDEXED BY events_dimensions
         WHERE ts_ms>=?1 AND ts_ms<=?3 AND event_type<>'system_note' GROUP BY 1,2 ORDER BY 2",
    )?;
    let mut rows = st.query(params![from, bin, to])?;
    while let Some(r) = rows.next()? {
        bins.entry(r.get(0)?)
            .or_default()
            .push((r.get(1)?, r.get(2)?));
    }
    for s in &mut active {
        s["bins"] = json!(bins.get(s["session_id"].as_str().unwrap_or("")));
    }
    let usage = objects(
        &c,
        "SELECT s.agent,u.model,count(*) calls,
            sum(CASE WHEN s.agent='codex'
                THEN max(coalesce(u.input_tokens,0)-coalesce(u.cache_read_tokens,0),0)
                ELSE coalesce(u.input_tokens,0) END) input,
            sum(u.cache_read_tokens) cache_read,sum(u.cache_write_tokens) cache_write,
            sum(u.output_tokens) output,count(u.cost_usd) priced,sum(u.cost_usd) cost
         FROM event_usage u JOIN sessions s USING(session_id)
         WHERE u.ts_ms>=? AND coalesce(u.model,'')<>'<synthetic>'
         GROUP BY 1,2 ORDER BY output DESC",
        [from],
    )?;
    let sources = objects(
        &c,
        "SELECT host,agent,sum(event_count>0) sessions,sum(event_count) events,
            max(last_event_at) FILTER (WHERE event_count>0) latest
         FROM sessions GROUP BY 1,2 HAVING sessions>0 ORDER BY host,latest DESC",
        [],
    )?;
    Ok(json!({"now":to,"from":from,"bin":bin,"sessions":active,"usage":usage,"sources":sources}))
}

#[derive(Deserialize)]
pub struct Find {
    q: String,
    agent: Option<String>,
    host: Option<String>,
    project: Option<String>,
}
/// Plain words match as typed, with the last one as a prefix. Quotes and FTS
/// operators pass through.
fn match_query(q: &str) -> String {
    if q.contains('"')
        || q.split_whitespace()
            .any(|w| matches!(w, "AND" | "OR" | "NOT"))
    {
        return q.to_owned();
    }
    let words: Vec<_> = q
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .take(24)
        .collect();
    let last = words.len().saturating_sub(1);
    words
        .iter()
        .enumerate()
        .map(|(i, w)| {
            let prefix = i == last && w.chars().count() > 2 && !q.ends_with(' ');
            format!("\"{w}\"{}", if prefix { "*" } else { "" })
        })
        .collect::<Vec<_>>()
        .join(" ")
}
pub fn find(db: &Db, p: Find) -> Result<Value> {
    let query = match_query(p.q.trim());
    if query.is_empty() {
        return Ok(json!({"sessions":[],"events":[]}));
    }
    let c = db.conn()?;
    let args = params![query, given(&p.agent), given(&p.host), given(&p.project)];
    // People look for what was said, and recently. Rank is negative, so scale it:
    // prompts and replies weigh more, and 90 days halves a match.
    // Control characters mark matches, since code is full of brackets.
    let mut sessions = objects(
        &c,
        "SELECT s.session_id,s.agent,s.host,s.project,s.title,s.last_event_at,s.event_count,
            snippet(sessions_fts,-1,char(1),char(2),'…',18) snippet
         FROM sessions_fts JOIN sessions s ON s.rowid=sessions_fts.rowid
         WHERE sessions_fts MATCH ?1 AND s.event_count>0 AND (?2 IS NULL OR s.agent=?2)
            AND (?3 IS NULL OR s.host=?3) AND (?4 IS NULL OR s.project=?4)
         ORDER BY sessions_fts.rank LIMIT 8",
        args,
    )?;
    let mut events = objects(
        &c,
        "SELECT e.session_id,e.seq,e.event_type,e.tool_name,e.ts_ms,s.agent,s.host,s.project,
            s.title,s.event_count,snippet(events_fts,0,char(1),char(2),'…',22) snippet
         FROM events_fts JOIN events e ON e.id=events_fts.rowid JOIN sessions s USING(session_id)
         WHERE events_fts MATCH ?1 AND e.event_type<>'system_note' AND (?2 IS NULL OR s.agent=?2)
            AND (?3 IS NULL OR s.host=?3) AND (?4 IS NULL OR s.project=?4)
         ORDER BY events_fts.rank
            * CASE e.event_type WHEN 'user_message' THEN 2.0 WHEN 'assistant_message' THEN 1.6
                WHEN 'tool_call' THEN 1.1 ELSE 1.0 END
            / (1.0+max(0,?5-e.ts_ms)/7776000000.0)
         LIMIT 80",
        params![
            query,
            given(&p.agent),
            given(&p.host),
            given(&p.project),
            now()
        ],
    )?;
    let mut seen = std::collections::HashSet::new();
    events.retain(|e| seen.insert(format!("{}{}", e["session_id"], e["snippet"])));
    events.truncate(40);
    add_titles(&c, &mut sessions)?;
    add_titles(&c, &mut events)?;
    Ok(json!({"sessions":sessions,"events":events}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lake(sessions: Value, events: Value) -> Result<(tempfile::TempDir, Db)> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(&dir.path().join("db"))?;
        db.ingest(serde_json::from_value(
            json!({"sessions":sessions,"events":events}),
        )?)?;
        Ok((dir, db))
    }
    fn open(db: &Db, id: &str) -> Result<Value> {
        session(
            db,
            Session {
                id: id.into(),
                known: None,
            },
        )
    }

    #[test]
    fn prompts_are_separated_from_harness_text() {
        assert_eq!(
            classify_prompt("<system-reminder>\nrules\n</system-reminder>\nship it"),
            Prompt::Typed("ship it".into())
        );
        assert_eq!(
            classify_prompt("<system-reminder id=\"7\">only</system-reminder>"),
            Prompt::Empty
        );
        assert_eq!(
            classify_prompt("<USER_REQUEST>\nbuild it\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"),
            Prompt::Typed("build it".into())
        );
        assert!(failed("Exit code: 2\nWall time: 1s", "") && failed("Script failed\n", ""));
        assert!(!failed("Exit code: 0\n", "") && !failed("the docs mention exit codes", ""));
        assert_eq!(
            classify_prompt("[bb message from thread:thr_1]\nreview it"),
            Prompt::Relayed("From another agent", "review it".into())
        );
        assert!(matches!(
            classify_prompt("<task-notification>\n<task-id>1"),
            Prompt::Injected("Background task finished", _)
        ));
    }

    #[test]
    fn parallel_results_pair_by_id_even_out_of_order() -> Result<()> {
        let call = |id: &str, cmd: &str| {
            json!({"id":id,"name":"Bash","input":{"command":cmd}}).to_string()
        };
        let (_dir, db) = lake(
            json!([{"session_id":"s","host":"h","agent":"claude"}]),
            json!([
                {"session_id":"s","event_type":"tool_call","tool_name":"Bash","ts_ms":1000,"content":call("a","slow")},
                {"session_id":"s","event_type":"tool_call","tool_name":"Bash","ts_ms":1000,"content":call("b","fast")},
                {"session_id":"s","event_type":"tool_result","ts_ms":2000,"content":"Exit code 1\nno",
                 "metadata":{"message":{"content":[{"tool_use_id":"b","content":"quoted \"tool_use_id\":\"a\""}]}}},
                {"session_id":"s","event_type":"tool_result","ts_ms":9000,"content":"done",
                 "metadata":{"message":{"content":[{"tool_use_id":"a"}]}}}
            ]),
        )?;
        let v = open(&db, "s")?;
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(
            (&items[0]["text"], &items[0]["end"]),
            (&json!("slow"), &json!(9000))
        );
        assert_eq!(
            (&items[1]["text"], &items[1]["end"]),
            (&json!("fast"), &json!(2000))
        );
        assert_eq!(items[1]["failed"], true);
        assert!(items[0].get("failed").is_none());
        Ok(())
    }

    #[test]
    fn calls_without_arguments_or_a_name_still_have_text_and_label() -> Result<()> {
        let (_dir, db) = lake(
            json!([{"session_id":"s","host":"h","agent":"claude"}]),
            json!([
                {"session_id":"s","event_type":"tool_call","tool_name":"Poll","ts_ms":1000,
                 "content":json!({"id":"a","name":"Poll","input":{}}).to_string()},
                {"session_id":"s","event_type":"tool_call","ts_ms":2000,"content":"{}"}
            ]),
        )?;
        let v = open(&db, "s")?;
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["text"], "");
        assert!(items
            .iter()
            .all(|i| i["text"].is_string() && i["label"].is_string()));
        Ok(())
    }

    #[test]
    fn hook_copies_collapse_but_later_repeats_stay() -> Result<()> {
        let (_dir, db) = lake(
            json!([{"session_id":"s","host":"h","agent":"claude"}]),
            json!([
                {"session_id":"s","event_type":"user_message","ts_ms":1000,"content":"continue"},
                {"session_id":"s","event_type":"user_message","ts_ms":1100,"content":"continue"},
                {"session_id":"s","event_type":"system_note","ts_ms":1200,"content":"{}"},
                {"session_id":"s","event_type":"assistant_message","ts_ms":2000,"content":"{\"signature\":\"x\",\"thinking\":\"hm\"}"},
                {"session_id":"s","event_type":"user_message","ts_ms":500000,"content":"continue"}
            ]),
        )?;
        let v = open(&db, "s")?;
        let kinds: Vec<_> = v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["user", "thinking", "user"]);
        assert_eq!(v["hidden"], 2);
        assert_eq!(v["session"]["title"], "continue");
        Ok(())
    }

    #[test]
    fn subagents_nest_under_parents_and_orphans_stay_visible() -> Result<()> {
        let (_dir, db) = lake(
            json!([
                {"session_id":"p","host":"h","agent":"codex"},
                {"session_id":"c","host":"h","agent":"codex","metadata":{"parent_session_id":"p"}},
                {"session_id":"o","host":"h","agent":"codex","metadata":{"parent_session_id":"gone"}}
            ]),
            json!([
                {"session_id":"p","event_type":"user_message","ts_ms":3000,"content":"parent"},
                {"session_id":"p","event_type":"tool_call","tool_name":"spawn_agent","ts_ms":1900,
                 "content":"{\"arguments\":\"{\\\"task_name\\\":\\\"check_locks\\\"}\"}"},
                {"session_id":"c","event_type":"user_message","ts_ms":2000,"content":"child"},
                {"session_id":"o","event_type":"user_message","ts_ms":1000,"content":"orphan"}
            ]),
        )?;
        let ids = |v: &Value| -> Vec<String> {
            v["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s["session_id"].as_str().unwrap().to_owned())
                .collect()
        };
        let roots = sessions(&db, Sessions::default())?;
        assert_eq!(ids(&roots), ["p", "o"]);
        assert_eq!(roots["sessions"][0]["children"], 1);
        let nested = sessions(
            &db,
            Sessions {
                parent: Some("p".into()),
                ..Default::default()
            },
        )?;
        assert_eq!(ids(&nested), ["c"]);
        assert_eq!(open(&db, "p")?["children"][0]["title"], "check locks");
        Ok(())
    }

    #[test]
    fn unchanged_sessions_return_early_and_search_marks_matches() -> Result<()> {
        let (_dir, db) = lake(
            json!([{"session_id":"s","host":"h","agent":"pi"}]),
            json!([{"session_id":"s","event_type":"user_message","ts_ms":1000,"content":"tune the llama-swap [cache]"}]),
        )?;
        let v = session(
            &db,
            Session {
                id: "s".into(),
                known: Some(1),
            },
        )?;
        assert_eq!(v["unchanged"], true);
        assert_eq!(match_query("llama-swap ca"), "\"llama\" \"swap\" \"ca\"");
        let hits = find(
            &db,
            Find {
                q: "llama-sw cach".into(),
                agent: None,
                host: None,
                project: None,
            },
        );
        assert!(hits?["events"].as_array().unwrap().is_empty());
        let hits = find(
            &db,
            Find {
                q: "llama-swap cach".into(),
                agent: None,
                host: None,
                project: None,
            },
        )?;
        assert_eq!(hits["events"][0]["seq"], 1);
        assert!(hits["events"][0]["snippet"]
            .as_str()
            .unwrap()
            .contains("[\u{1}cache\u{2}]"));
        assert_eq!(
            fleet(&db, Fleet { hours: None })?["sources"][0]["host"],
            "h"
        );
        Ok(())
    }
}
