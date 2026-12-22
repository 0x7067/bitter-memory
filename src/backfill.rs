use crate::{
    client::{atomic, digest, lock, spool_append, Client},
    config::Config,
    models::*,
};
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{BufRead, BufReader, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use walkdir::WalkDir;

#[path = "cursor.rs"]
mod cursor;
#[path = "jcode.rs"]
mod jcode;

pub fn field<'a>(v: &'a Value, names: &[&str]) -> &'a str {
    names.iter().find_map(|n| v.get(n)?.as_str()).unwrap_or("")
}
pub fn project(cwd: &str) -> String {
    Path::new(cwd)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn timestamp(v: &Value) -> Option<i64> {
    // Agent logs mix Unix seconds with millisecond timestamps. Explicit
    // ts_ms fields bypass this heuristic, including in synthetic fixtures.
    let number = v.as_f64().or_else(|| v.as_str()?.parse::<f64>().ok());
    if let Some(n) = number {
        return match n {
            1_000_000_000.0..10_000_000_000.0 => Some((n * 1000.).round() as i64),
            1_000_000_000_000.0..10_000_000_000_000.0 => Some(n as i64),
            _ => None,
        };
    }
    chrono::DateTime::parse_from_rfc3339(v.as_str()?)
        .ok()
        .map(|d| d.timestamp_millis())
}
fn content(v: &Value) -> String {
    v.as_str()
        .map(String::from)
        .unwrap_or_else(|| v.to_string())
}
fn role_type(role: &str) -> &'static str {
    match role {
        "user" => "user_message",
        "assistant" => "assistant_message",
        "tool" | "toolResult" => "tool_result",
        _ => "system_note",
    }
}
pub fn parse_record(s: &mut SessionUpsert, record: Value, origin: &str) -> Vec<EventInput> {
    parse_line(s, record, origin, false)
}
// `inherited` marks a session header copied from an ancestor. A forked Codex
// rollout repeats its parent's header after its own, which must not move the
// rest of the file into the parent session.
fn parse_line(
    s: &mut SessionUpsert,
    record: Value,
    origin: &str,
    inherited: bool,
) -> Vec<EventInput> {
    let v = &record;
    let ty = field(v, &["type"]);
    let payload = &v["payload"];
    let header = match ty {
        "session_meta" => payload,
        "session" => v,
        _ => &Value::Null,
    };
    // Codex writes a unique thread id in `id`; subagent rollouts keep the
    // parent thread in `session_id` and link back with `parent_thread_id`.
    // Prefer the rollout's own id so subagent traces stay separate sessions.
    let id = if ty == "session_meta" {
        let id = field(header, &["id", "session_id"]);
        if id.is_empty() {
            field(v, &["sessionId", "session_id"])
        } else {
            id
        }
    } else {
        let id = field(header, &["session_id", "id"]);
        if id.is_empty() {
            field(v, &["sessionId", "session_id"])
        } else {
            id
        }
    };
    // Claude subagent transcripts carry the parent's sessionId on every record.
    let sidechain = field(v, &["agentId"]);
    if v["isSidechain"] == true && !sidechain.is_empty() && !id.is_empty() {
        s.session_id = format!("{id}:agent-{sidechain}");
        s.metadata = Some(json!({"parent_session_id": id, "thread_source": "subagent"}));
    } else if !id.is_empty() && !inherited {
        s.session_id = id.into()
    }
    if ty == "session_meta" && !inherited {
        if let Some(parent) = header
            .get("parent_thread_id")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
        {
            s.metadata = Some(json!({
                "parent_session_id": parent,
                "thread_source": header.get("thread_source").cloned().unwrap_or(Value::Null),
            }));
        }
    }
    let cwd = [
        field(header, &["cwd"]),
        field(v, &["cwd"]),
        field(payload, &["cwd"]),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .filter(|_| !inherited);
    if let Some(cwd) = cwd {
        s.cwd = cwd.into();
        s.project = project(cwd)
    }
    if let Some(branch) = v["gitBranch"]
        .as_str()
        .or_else(|| header.pointer("/git/branch").and_then(Value::as_str))
        .filter(|_| !inherited)
    {
        s.branch = branch.into()
    }
    let ts = timestamp(&v["timestamp"])
        .or_else(|| timestamp(&v["created_at"]))
        .or_else(|| v["ts_ms"].as_i64().filter(|t| *t > 0))
        .or_else(|| v.pointer("/snapshot/timestamp").and_then(timestamp));
    if s.started_at.is_none() {
        s.started_at = ts
    }
    let msg = if v["message"].is_object() {
        &v["message"]
    } else if payload.is_object() {
        payload
    } else {
        v
    };
    let role = field(msg, &["role"]);
    let role = if role.is_empty() {
        match ty {
            "USER_INPUT" | "user" => "user",
            "PLANNER_RESPONSE" | "assistant" => "assistant",
            _ => "system",
        }
    } else {
        role
    };
    let mut events = vec![];
    let mut add = |kind: &str, role: &str, tool: &str, text: String| {
        let key = digest(format!(
            "{}\0{}\0{}\0{}\0{}",
            s.agent,
            s.session_id,
            origin,
            events.len(),
            digest(text.as_bytes())
        ));
        events.push(EventInput {
            session_id: s.session_id.clone(),
            event_type: kind.into(),
            content: text,
            role: role.into(),
            tool_name: tool.into(),
            ts_ms: ts,
            seq: None,
            dedupe_key: Some(key),
            metadata: if events.is_empty() {
                Value::Null
            } else {
                json!({"origin":origin})
            },
        });
    };
    let mt = field(msg, &["type"]);
    let tool = field(msg, &["name", "tool_name", "toolName"]);
    match mt {
        "agent_message" | "user_message" if msg["message"].is_string() => {
            let speaker = if mt == "agent_message" {
                "assistant"
            } else {
                "user"
            };
            add(role_type(speaker), speaker, tool, content(&msg["message"]));
        }
        "function_call" | "custom_tool_call" | "tool_use" | "toolCall" => {
            add("tool_call", "assistant", tool, content(msg))
        }
        "function_call_output" | "custom_tool_call_output" | "tool_result" => add(
            "tool_result",
            "tool",
            tool,
            content(msg.get("output").or(msg.get("content")).unwrap_or(msg)),
        ),
        _ => {
            if let Some(parts) = msg["content"].as_array() {
                for part in parts {
                    match field(part, &["type"]) {
                        "tool_use" | "toolCall" | "function_call" => add(
                            "tool_call",
                            "assistant",
                            field(part, &["name"]),
                            content(part),
                        ),
                        "tool_result" | "function_call_output" => add(
                            "tool_result",
                            "tool",
                            tool,
                            content(part.get("content").or(part.get("output")).unwrap_or(part)),
                        ),
                        _ => add(
                            role_type(role),
                            role,
                            tool,
                            content(part.get("text").unwrap_or(part)),
                        ),
                    }
                }
            } else if let Some(val) = msg.get("content").or(msg.get("text")) {
                add(role_type(role), role, tool, content(val))
            }
            if let Some(calls) = msg["tool_calls"].as_array() {
                for call in calls {
                    add(
                        "tool_call",
                        "assistant",
                        field(call, &["name"]),
                        content(call),
                    )
                }
            }
        }
    }
    if events.is_empty() {
        let kind = if ty.contains("compact") {
            "compaction"
        } else {
            role_type(role)
        };
        events.push(EventInput {
            session_id: s.session_id.clone(),
            event_type: kind.into(),
            content: content(v),
            role: role.into(),
            tool_name: tool.into(),
            ts_ms: ts,
            seq: None,
            dedupe_key: Some(digest(format!(
                "{}:{}:{origin}:{}",
                s.agent,
                s.session_id,
                digest(v.to_string())
            ))),
            metadata: Value::Null,
        })
    }
    // Codex sends its approval reviewer a replayed transcript as user input.
    if s.metadata
        .as_ref()
        .is_some_and(|m| m["thread_source"] == "guardian_review")
    {
        for event in &mut events {
            if event.event_type == "user_message" {
                event.event_type = "system_note".into();
            }
        }
    }
    // The fallback above guarantees a first event. Only it carries the full record.
    events[0].metadata = record;
    events
}
#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    offset: u64,
    first: String,
    session: SessionUpsert,
    #[serde(default)]
    last_ts: Option<i64>,
    #[serde(default)]
    db_pos: (i64, String),
}
type State = BTreeMap<String, Cursor>;
// Checkpoints are atomically replaced, so dry runs can safely read a
// consistent snapshot without creating a directory or lock file.
fn checkpoint_lock(path: &Path, dry: bool) -> Result<Option<File>> {
    if dry {
        Ok(None)
    } else {
        lock(&path.with_extension("lock"), true)
    }
}
fn state(path: &Path) -> Result<State> {
    match fs::read(path) {
        Ok(buf) => Ok(serde_json::from_slice(&buf)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::new()),
        Err(e) => Err(e.into()),
    }
}
fn checkpoint(path: &Path, s: &State) -> Result<()> {
    atomic(path, |f| {
        serde_json::to_writer(&mut *f, s)?;
        f.write_all(b"\n")?;
        Ok(())
    })
}
fn fallback(path: &Path, src: &str) -> String {
    if src == "antigravity" {
        if let Some(name) = path.ancestors().nth(3).and_then(Path::file_name) {
            return name.to_string_lossy().into_owned();
        }
    }
    path.file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn file_mtime_ms(meta: &fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
}
fn apply_timestamps(
    session: &mut SessionUpsert,
    events: &mut [EventInput],
    last_ts: &mut Option<i64>,
    fallback_ts: Option<i64>,
) {
    for event in events {
        if let Some(t) = event.ts_ms {
            *last_ts = Some(t);
        } else if let Some(t) = (*last_ts).or(fallback_ts) {
            event.ts_ms = Some(t);
        }
    }
    if session.started_at.is_none() {
        session.started_at = (*last_ts).or(fallback_ts);
    }
}
// Codex moves a rollout to archived_sessions without changing its filename.
// Preserve the original dedupe keys when an already captured session moves.
fn transcript_origin(src: &str, path: &Path) -> PathBuf {
    if src == "codex" {
        if let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|v| v.to_str()))
        {
            if dir.ends_with("archived_sessions") {
                if let Some(date) = name
                    .strip_prefix("rollout-")
                    .and_then(|s| s.get(..10))
                    .and_then(|s| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
                {
                    return dir
                        .with_file_name("sessions")
                        .join(date.format("%Y/%m/%d").to_string())
                        .join(name);
                }
            }
        }
    }
    path.to_owned()
}
pub fn tail(
    c: &Config,
    src: &str,
    path: &Path,
    initial: Option<&SessionUpsert>,
    state_path: &Path,
    limit: usize,
    dry: bool,
) -> Result<usize> {
    let _guard = checkpoint_lock(state_path, dry)?;
    let mut state = state(state_path)?;
    let key = format!("{src}:{}", path.display());
    let mut reader = BufReader::new(File::open(path)?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    if !first.ends_with('\n') {
        return Ok(0);
    }
    let fingerprint = digest(&first);
    let meta = reader.get_ref().metadata()?;
    let length = meta.len();
    let fallback_ts = file_mtime_ms(&meta);
    let cursor = state.entry(key.clone()).or_default();
    if cursor.first != fingerprint || cursor.offset > length {
        *cursor = Cursor {
            first: fingerprint,
            session: initial.cloned().unwrap_or_else(|| SessionUpsert {
                agent: src.into(),
                host: c.host.clone(),
                session_id: fallback(path, src),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
    let original = transcript_origin(src, path);
    let mut offset = cursor.offset;
    let mut session = cursor.session.clone();
    let mut last_ts = cursor.last_ts;
    reader.seek(SeekFrom::Start(offset))?;
    let mut count = 0;
    let mut buf = String::new();
    while count < limit {
        let mut batch = Batch::default();
        let mut read = 0;
        let mut bytes = 0;
        while count + read < limit && read < 64 && bytes < 1024 * 1024 {
            buf.clear();
            let n = reader.read_line(&mut buf)?;
            if n == 0 || !buf.ends_with('\n') {
                break;
            }
            let raw = buf.trim_end_matches(['\r', '\n']);
            let v: Value = serde_json::from_str(raw)
                .unwrap_or_else(|_| json!({"type":"unparsed","content":raw}));
            let origin = format!("{}:{offset}", original.display());
            let inherited = src == "codex" && offset > 0 && v["type"] == "session_meta";
            let mut events = parse_line(&mut session, v, &origin, inherited);
            apply_timestamps(&mut session, &mut events, &mut last_ts, fallback_ts);
            if batch
                .sessions
                .last()
                .is_none_or(|s| s.session_id != session.session_id)
            {
                batch.sessions.push(session.clone())
            } else {
                *batch.sessions.last_mut().unwrap() = session.clone()
            }
            batch.events.extend(events);
            offset += n as u64;
            bytes += n;
            read += 1;
        }
        if read == 0 {
            break;
        }
        if !dry {
            spool_append(c, batch)?;
            let cursor = state.get_mut(&key).unwrap();
            cursor.offset = offset;
            cursor.session = session.clone();
            cursor.last_ts = last_ts;
            checkpoint(state_path, &state)?;
        }
        count += read;
    }
    Ok(count)
}
fn opencode(c: &Config, path: &Path, progress: &Path, limit: usize, dry: bool) -> Result<usize> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let table_exists = |name: &str| {
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)",
            [name],
            |row| row.get::<_, bool>(0),
        )
    };
    let legacy = table_exists("part")?;
    let modern = table_exists("session_message")?;
    anyhow::ensure!(
        legacy || modern,
        "unrecognized OpenCode schema: {}",
        path.display()
    );
    let mut count = 0;
    for v2 in [false, true] {
        if count < limit && (if v2 { modern } else { legacy }) {
            count += opencode_rows(c, &conn, path, progress, limit - count, dry, v2)?;
        }
    }
    Ok(count)
}

fn opencode_rows(
    c: &Config,
    conn: &Connection,
    path: &Path,
    progress: &Path,
    limit: usize,
    dry: bool,
    v2: bool,
) -> Result<usize> {
    let _guard = checkpoint_lock(progress, dry)?;
    let mut state = state(progress)?;
    let source = if v2 { "opencode-v2" } else { "opencode" };
    let key = format!("{source}:{}", path.display());
    let mut pos = state.entry(key.clone()).or_default().db_pos.clone();
    let mut st = conn.prepare(if v2 {
        "SELECT t.ts,t.k,t.data,t.session_id,s.directory,coalesce(s.title,''),t.created,t.role,t.kind
         FROM (
             SELECT m.time_updated ts, 'm:'||m.id k, m.data, m.session_id,
                    m.time_created created, m.type role, 'message' kind
             FROM session_message m
             UNION ALL
             SELECT p.time_updated, 'p:'||p.message_id||':'||p.ordinal, p.data, p.session_id,
                    p.time_created, m.type, p.type
             FROM session_part p JOIN session_message m ON m.id=p.message_id
         ) t JOIN session_v2 s ON s.id=t.session_id
         WHERE (t.ts,t.k)>(?1,?2) ORDER BY t.ts,t.k LIMIT ?3"
    } else {
        "SELECT t.ts,t.k,t.data,t.session_id,s.directory,s.title,t.created,t.role,NULL
         FROM (
             SELECT m.time_updated ts, 'm:'||m.id k, m.data, m.session_id,
                    m.time_created created, json_extract(m.data,'$.role') role
             FROM message m
             UNION ALL
             SELECT p.time_updated, 'p:'||p.id, p.data, p.session_id,
                    p.time_created, json_extract(m.data,'$.role')
             FROM part p JOIN message m ON m.id=p.message_id
         ) t JOIN session s ON s.id=t.session_id
         WHERE (t.ts,t.k)>(?1,?2) ORDER BY t.ts,t.k LIMIT ?3"
    })?;
    let mut rows = st.query(params![pos.0, pos.1, limit.min(i64::MAX as usize) as i64])?;
    let mut count = 0;
    let mut b = Batch::default();
    let mut bytes = 0;
    while let Some(r) = rows.next()? {
        pos = (r.get(0)?, r.get(1)?);
        let raw: String = r.get(2)?;
        let v: Value = serde_json::from_str(&raw)?;
        let id: String = r.get(3)?;
        let cwd: String = r.get(4)?;
        let ts: i64 = r.get(6)?;
        let role: String = r.get::<_, Option<String>>(7)?.unwrap_or_default();
        let row_kind: Option<String> = r.get(8)?;
        let ty = row_kind.as_deref().unwrap_or_else(|| field(&v, &["type"]));
        let result = v.pointer("/state/output").or(v.pointer("/state/error"));
        let kind = match ty {
            "tool" => "tool_call",
            "text" => role_type(&role),
            "message" if matches!(role.as_str(), "user" | "assistant") => role_type(&role),
            _ => "system_note",
        };
        b.sessions.push(SessionUpsert {
            session_id: id.clone(),
            agent: "opencode".into(),
            host: c.host.clone(),
            project: project(&cwd),
            cwd,
            title: r.get(5)?,
            started_at: Some(ts),
            ..Default::default()
        });
        let event_key = digest(format!("{source}:{}:{}:{}", pos.1, pos.0, digest(&raw)));
        // OpenCode stores the same usage on message revisions and their
        // step-finish parts. v2 keeps the part kind in SQL, outside data.
        let mut metadata = v.clone();
        if let Some(object) = metadata.as_object_mut() {
            if pos.1.starts_with("p:") {
                object.insert("bm_opencode_kind".into(), json!("part"));
                if v2 {
                    object.entry("type").or_insert_with(|| json!(ty));
                }
            } else {
                object.insert("bm_opencode_kind".into(), json!("message"));
                object.insert("bm_usage_key".into(), json!(format!("opencode:{}", pos.1)));
            }
        }
        let event = EventInput {
            session_id: id,
            event_type: kind.into(),
            role,
            tool_name: if v2 && ty == "tool" {
                field(&v, &["tool", "name"])
            } else {
                field(&v, &["tool"])
            }
            .into(),
            content: v
                .get("text")
                .or(v.pointer("/state/input"))
                .or_else(|| (v2 && ty == "message").then(|| v.get("content")).flatten())
                .map(content)
                .unwrap_or_else(|| raw.clone()),
            metadata,
            seq: None,
            dedupe_key: Some(event_key.clone()),
            ts_ms: Some(ts),
        };
        if let Some(output) = result.filter(|_| ty == "tool") {
            let result = EventInput {
                event_type: "tool_result".into(),
                role: "tool".into(),
                content: content(output),
                dedupe_key: Some(format!("{event_key}:result")),
                ..event.clone()
            };
            b.events.extend([event, result]);
        } else {
            b.events.push(event);
        }
        count += 1;
        bytes += raw.len();
        if b.events.len() >= 64 || bytes >= 1024 * 1024 {
            if !dry {
                spool_append(c, std::mem::take(&mut b))?;
                state.get_mut(&key).unwrap().db_pos = pos.clone();
                checkpoint(progress, &state)?;
            } else {
                b = Batch::default()
            }
            bytes = 0
        }
    }
    if !dry && !b.events.is_empty() {
        spool_append(c, b)?;
        state.get_mut(&key).unwrap().db_pos = pos;
        checkpoint(progress, &state)?
    }
    Ok(count)
}
pub async fn run(
    client: &Client,
    src: &str,
    limit: usize,
    dry: bool,
    replay_id: Option<&str>,
) -> Result<Value> {
    let home = dirs::home_dir().context("home unavailable")?;
    let progress = match replay_id {
        Some(id) => {
            anyhow::ensure!(!id.is_empty(), "empty replay ID");
            client
                .config
                .state(&format!("backfill-replay-{}.json", digest(id)))
        }
        None => client.config.state("backfill-state.json"),
    };
    let imported = collect(&client.config, &home, src, limit, dry, &progress);
    // A later source can fail after earlier sources have already committed to the spool.
    let flushed = if !dry {
        client.spool_flush().await.map(|_| ())
    } else {
        Ok(())
    };
    let count = imported?;
    flushed?;
    Ok(json!({"records":count,"dry_run":dry}))
}

fn collect(
    c: &Config,
    home: &Path,
    src: &str,
    limit: usize,
    dry: bool,
    progress: &Path,
) -> Result<usize> {
    let mut count = 0;
    let mut failures = Vec::new();
    let codex = std::env::var_os("CODEX_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".codex"));
    for (source, root) in [
        ("claude", home.join(".claude/projects")),
        ("codex", codex.join("sessions")),
        ("codex", codex.join("archived_sessions")),
        ("pi", home.join(".pi")),
        ("antigravity", home.join(".gemini/antigravity-cli/brain")),
        ("opencode", home.join(".local/share/opencode/opencode.db")),
        ("jcode", home.join(".jcode/sessions")),
        ("cursor", home.to_owned()),
    ] {
        if (src != "all" && src != source) || count >= limit {
            continue;
        }
        // A damaged source must not starve the rest of the fleet history.
        match root.try_exists() {
            Ok(false) => continue,
            Err(e) => {
                failures.push(format!("{source}: {e}"));
                continue;
            }
            Ok(true) => {}
        }
        if matches!(source, "cursor" | "opencode") {
            let result = if source == "cursor" {
                cursor::import(c, home, progress, limit - count, dry)
            } else {
                opencode(c, &root, progress, limit - count, dry)
            };
            match result {
                Ok(n) => count += n,
                Err(e) => failures.push(format!("{source}: {e:#}")),
            }
            continue;
        }
        let walk = WalkDir::new(&root).sort_by_file_name();
        let (walk, ext) = if source == "jcode" {
            (walk.max_depth(1), "json")
        } else {
            (walk, "jsonl")
        };
        for entry in walk
            .into_iter()
            .filter_entry(|e| !matches!(e.file_name().to_str(), Some("node_modules" | ".git")))
        {
            if count >= limit {
                break;
            }
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    failures.push(e.to_string());
                    continue;
                }
            };
            let path = entry.path();
            if !entry.file_type().is_file() || path.extension().is_none_or(|e| e != ext) {
                continue;
            }
            if source == "antigravity" && !path.ends_with(".system_generated/logs/transcript.jsonl")
            {
                continue;
            }
            let result = if source == "jcode" {
                jcode::import(c, path, progress, limit - count, dry)
            } else {
                tail(c, source, path, None, progress, limit - count, dry)
            };
            match result {
                Ok(n) => count += n,
                Err(e) => failures.push(format!("{}: {e:#}", path.display())),
            }
        }
    }
    if !failures.is_empty() {
        anyhow::bail!(
            "{} backfill error(s), first: {}",
            failures.len(),
            failures[0]
        );
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_backfill_imports_both_schemas_and_checkpoints_full_batches() {
        let temp = tempfile::tempdir().unwrap();
        let db = temp.path().join("opencode.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(r#"
            CREATE TABLE session (id, directory, title);
            CREATE TABLE message (id, session_id, time_created, time_updated, data);
            CREATE TABLE part (id, session_id, message_id, time_created, time_updated, data);
            CREATE TABLE session_v2 (id, directory, title);
            CREATE TABLE session_message (id, session_id, time_created, time_updated, data, type);
            CREATE TABLE session_part (message_id, session_id, ordinal, time_created, time_updated, data, type);
            INSERT INTO session VALUES ('legacy', '/work/demo', 'Legacy');
            INSERT INTO session_v2 VALUES ('modern', '/work/demo', NULL);
            WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<65)
            INSERT INTO message SELECT i, 'legacy', i, i, '{"role":"user"}' FROM n;
            INSERT INTO session_message VALUES ('m', 'modern', 1, 1, '{"text":"modern prompt"}', 'user');
            INSERT INTO session_part VALUES ('m', 'modern', 0, 1, 1, '{"text":"modern part"}', 'text');
        "#).unwrap();
        let c = Config {
            spool_dir: temp.path().join("spool"),
            ..Default::default()
        };
        let progress = temp.path().join("progress.json");
        assert_eq!(opencode(&c, &db, &progress, 100, true).unwrap(), 67);
        assert_eq!(opencode(&c, &db, &progress, 100, false).unwrap(), 67);
        assert_eq!(opencode(&c, &db, &progress, 100, false).unwrap(), 0);
        let output: String = fs::read_dir(&c.spool_dir)
            .unwrap()
            .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        assert!(output.contains("modern prompt"));
        assert!(output.contains("modern part"));
    }
    #[tokio::test]
    async fn opencode_counts_only_latest_message_usage() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source.db");
        let conn = Connection::open(&source).unwrap();
        conn.execute_batch(r#"
            CREATE TABLE session_v2 (id, directory, title);
            CREATE TABLE session_message (id, session_id, time_created, time_updated, data, type);
            CREATE TABLE session_part (message_id, session_id, ordinal, time_created, time_updated, data, type);
            INSERT INTO session_v2 VALUES ('s','/test',NULL);
            INSERT INTO session_message VALUES ('m','s',1,1,'{"tokens":{"input":10},"cost":1}', 'assistant');
            INSERT INTO session_part VALUES ('m','s',0,1,1,'{"tokens":{"input":10},"cost":1}', 'step-finish');
        "#).unwrap();
        let c = Config {
            spool_dir: temp.path().join("spool"),
            db_path: temp.path().join("local.db"),
            ..Default::default()
        };
        let progress = temp.path().join("state");
        assert_eq!(opencode(&c, &source, &progress, 100, false).unwrap(), 2);
        conn.execute_batch(r#"UPDATE session_message SET time_updated=2, data='{"tokens":{"input":20},"cost":2}';"#).unwrap();
        assert_eq!(opencode(&c, &source, &progress, 100, false).unwrap(), 1);
        let db = crate::db::Db::open(&c.db_path).unwrap();
        Client::new(c).spool_flush().await.unwrap();
        let writer = db.conn().unwrap();
        assert_eq!(
            writer
                .query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
        let row: (i64, f64) = writer
            .query_row(
                "SELECT sum(input_tokens),sum(cost_usd) FROM event_usage",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, (20, 2.0));
    }

    #[test]
    fn timestamps_distinguish_seconds_millis_and_missing() {
        assert_eq!(timestamp(&json!(1750000000.123)), Some(1750000000123));
        assert_eq!(timestamp(&json!("1750000000123")), Some(1750000000123));
        assert_eq!(timestamp(&json!(0)), None);
    }

    #[test]
    fn codex_archive_preserves_identity() {
        let archived =
            Path::new("home/.codex/archived_sessions/rollout-2026-01-02T11-12-13-id.jsonl");
        let active =
            Path::new("home/.codex/sessions/2026/01/02/rollout-2026-01-02T11-12-13-id.jsonl");
        assert_eq!(transcript_origin("codex", archived), active);
        assert_eq!(transcript_origin("codex", active), active);
        assert_eq!(transcript_origin("claude", archived), archived);
    }

    #[test]
    fn backfill_continues_after_bad_file_and_replays_independently() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join(".claude/projects");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("bad.jsonl"), [255, 10]).unwrap();
        fs::write(
            root.join("good.jsonl"),
            format!(
                "{}\n{}\n",
                json!({"sessionId":"s"}),
                json!({"content":"hello"})
            ),
        )
        .unwrap();
        let config = Config {
            spool_dir: temp.path().join("spool"),
            ..Default::default()
        };
        let run = |name: &str, limit| {
            collect(
                &config,
                temp.path(),
                "claude",
                limit,
                false,
                &temp.path().join(name),
            )
        };
        assert!(run("normal", 10).is_err());
        fs::write(root.join("bad.jsonl"), "").unwrap();
        assert_eq!(run("normal", 10).unwrap(), 0);
        assert_eq!(run("replay", 1).unwrap(), 1);
        assert_eq!(run("replay", 10).unwrap(), 1);
        assert_eq!(run("replay", 10).unwrap(), 0);
    }

    #[test]
    fn only_first_event_owns_the_transcript_record() {
        let mut session = SessionUpsert::default();
        let record = json!({"role":"assistant","content":[
            {"type":"text","text":"checking"},
            {"type":"tool_use","name":"check"}
        ]});
        let events = parse_record(&mut session, record.clone(), "line");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].metadata, record);
        assert_eq!(events[1].metadata, json!({"origin":"line"}));

        let fallback = json!({"type":"compact","detail":42});
        let events = parse_record(&mut session, fallback.clone(), "next");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].metadata, fallback);
    }
    #[test]
    fn codex_subagent_rollout_keeps_its_own_session_and_parent_link() {
        let mut parent = SessionUpsert {
            session_id: "parent".into(),
            agent: "codex".into(),
            ..Default::default()
        };
        parse_record(
            &mut parent,
            json!({"type":"session_meta","payload":{"id":"parent","session_id":"parent","cwd":"/work/app","thread_source":"user"}}),
            "line",
        );
        assert_eq!(parent.session_id, "parent");
        let mut child = SessionUpsert {
            session_id: "placeholder".into(),
            agent: "codex".into(),
            ..Default::default()
        };
        parse_record(
            &mut child,
            json!({"type":"session_meta","payload":{"id":"child-thread","session_id":"parent","parent_thread_id":"parent","thread_source":"subagent","cwd":"/work/app"}}),
            "line",
        );
        assert_eq!(child.session_id, "child-thread");
        assert_eq!(
            child.metadata.as_ref().unwrap()["parent_session_id"],
            "parent"
        );
        assert_eq!(
            child.metadata.as_ref().unwrap()["thread_source"],
            "subagent"
        );
    }
    #[test]
    fn codex_guardian_review_input_is_not_a_user_turn() {
        let mut session = SessionUpsert {
            agent: "codex".into(),
            ..Default::default()
        };
        let message = json!({"type":"response_item","payload":{"type":"message","role":"user","content":[
            {"type":"input_text","text":">>> APPROVAL REQUEST START"},
            {"type":"input_text","text":"[1] user: ship it"}]}});
        for (source, expected) in [
            ("guardian_review", "system_note"),
            ("subagent", "user_message"),
        ] {
            parse_record(
                &mut session,
                json!({"type":"session_meta","payload":{"id":source,"session_id":"parent","parent_thread_id":"parent","thread_source":source}}),
                "meta",
            );
            let events = parse_record(&mut session, message.clone(), "line");
            assert_eq!(events.len(), 2);
            assert!(events.iter().all(|e| e.event_type == expected), "{source}");
            assert_eq!(events[1].content, "[1] user: ship it");
        }
    }
    #[test]
    fn codex_event_messages_keep_the_original_speaker_and_text() {
        let mut session = SessionUpsert {
            session_id: "s".into(),
            agent: "codex".into(),
            ..Default::default()
        };
        for (kind, role) in [("agent_message", "assistant"), ("user_message", "user")] {
            let v = json!({"type":"event_msg","payload":{"type":kind,"message":"two\nlines"}});
            let events = parse_record(&mut session, v.clone(), "line");
            assert_eq!(events[0].role, role);
            assert_eq!(events[0].event_type, format!("{role}_message"));
            assert_eq!(events[0].content, "two\nlines");
            assert_eq!(events[0].metadata, v);
        }
    }
    #[test]
    fn tail_inherits_previous_timestamp_for_metadata_lines() {
        let temp = tempfile::tempdir().unwrap();
        let transcript = temp.path().join("sess.jsonl");
        let lines = [
            json!({"sessionId":"s1","type":"user","timestamp":"2026-11-02T03:10:32Z","message":{"role":"user","content":"hello"}}),
            json!({"type":"file-history-snapshot","snapshot":{"timestamp":"2026-11-02T03:10:40Z"}}),
            json!({"type":"last-prompt","lastPrompt":"hello","sessionId":"s1"}),
        ];
        let body = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(&transcript, body).unwrap();
        let c = Config {
            spool_dir: temp.path().join("spool"),
            ..Default::default()
        };
        let state_path = temp.path().join("state.json");
        assert_eq!(
            tail(&c, "claude", &transcript, None, &state_path, 100, false).unwrap(),
            3
        );
        let spooled: String = fs::read_dir(&c.spool_dir)
            .unwrap()
            .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        let ts_values: Vec<i64> = spooled
            .lines()
            .filter_map(|l| {
                let v: Value = serde_json::from_str(l).ok()?;
                v.get("event")?.get("ts_ms")?.as_i64()
            })
            .collect();
        let t1 = chrono::DateTime::parse_from_rfc3339("2026-11-02T03:10:32Z")
            .unwrap()
            .timestamp_millis();
        let t2 = chrono::DateTime::parse_from_rfc3339("2026-11-02T03:10:40Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(ts_values, vec![t1, t2, t2]);
    }
}
