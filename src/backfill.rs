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
    v.as_i64().or_else(|| {
        chrono::DateTime::parse_from_rfc3339(v.as_str()?)
            .ok()
            .map(|d| d.timestamp_millis())
    })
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
pub fn parse_record(s: &mut SessionUpsert, v: &Value, origin: &str) -> Vec<EventInput> {
    let ty = field(v, &["type"]);
    let payload = &v["payload"];
    let header = match ty {
        "session_meta" => payload,
        "session" => v,
        _ => &Value::Null,
    };
    let id = field(header, &["session_id", "id"]);
    let id = if id.is_empty() {
        field(v, &["sessionId", "session_id"])
    } else {
        id
    };
    if !id.is_empty() {
        s.session_id = id.into()
    }
    let cwd = [
        field(header, &["cwd"]),
        field(v, &["cwd"]),
        field(payload, &["cwd"]),
    ]
    .into_iter()
    .find(|s| !s.is_empty());
    if let Some(cwd) = cwd {
        s.cwd = cwd.into();
        s.project = project(cwd)
    }
    if let Some(branch) = v["gitBranch"]
        .as_str()
        .or_else(|| header.pointer("/git/branch").and_then(Value::as_str))
    {
        s.branch = branch.into()
    }
    let ts = timestamp(&v["timestamp"])
        .or_else(|| timestamp(&v["created_at"]))
        .or_else(|| timestamp(&v["ts_ms"]));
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
                v.clone()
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
            metadata: v.clone(),
        })
    }
    events
}
#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    offset: u64,
    first: String,
    session: SessionUpsert,
    #[serde(default)]
    db_pos: (i64, String),
}
type State = BTreeMap<String, Cursor>;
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
pub fn tail(
    c: &Config,
    src: &str,
    path: &Path,
    initial: Option<&SessionUpsert>,
    state_path: &Path,
    limit: usize,
    dry: bool,
) -> Result<usize> {
    let _guard = lock(&state_path.with_extension("lock"), true)?;
    let mut state = state(state_path)?;
    let key = format!("{src}:{}", path.display());
    let mut reader = BufReader::new(File::open(path)?);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    if !first.ends_with('\n') {
        return Ok(0);
    }
    let fingerprint = digest(&first);
    let length = reader.get_ref().metadata()?.len();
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
    let mut offset = cursor.offset;
    let mut session = cursor.session.clone();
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
            let origin = format!("{}:{offset}", path.display());
            let events = parse_record(&mut session, &v, &origin);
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
            checkpoint(state_path, &state)?;
        }
        count += read;
    }
    Ok(count)
}
fn opencode(c: &Config, path: &Path, progress: &Path, limit: usize, dry: bool) -> Result<usize> {
    let _guard = lock(&progress.with_extension("lock"), true)?;
    let mut state = state(progress)?;
    let key = format!("opencode:{}", path.display());
    let mut pos = state.entry(key.clone()).or_default().db_pos.clone();
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut st = conn.prepare(
        "SELECT t.ts,t.k,t.data,t.session_id,s.directory,s.title,t.created,t.role
         FROM (
             SELECT m.time_updated ts, 'm:'||m.id k, m.data, m.session_id,
                    m.time_created created, json_extract(m.data,'$.role') role
             FROM message m
             UNION ALL
             SELECT p.time_updated, 'p:'||p.id, p.data, p.session_id,
                    p.time_created, json_extract(m.data,'$.role')
             FROM part p JOIN message m ON m.id=p.message_id
         ) t JOIN session s ON s.id=t.session_id
         WHERE (t.ts,t.k)>(?1,?2) ORDER BY t.ts,t.k LIMIT ?3",
    )?;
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
        let ty = field(&v, &["type"]);
        let result = v.pointer("/state/output").or(v.pointer("/state/error"));
        let kind = match ty {
            "tool" => "tool_call",
            "text" => role_type(&role),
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
        let key = digest(format!("opencode:{}:{}:{}", pos.1, pos.0, digest(&raw)));
        let event = EventInput {
            session_id: id,
            event_type: kind.into(),
            role,
            tool_name: field(&v, &["tool"]).into(),
            content: v
                .get("text")
                .or(v.pointer("/state/input"))
                .map(content)
                .unwrap_or_else(|| raw.clone()),
            metadata: v.clone(),
            seq: None,
            dedupe_key: Some(key.clone()),
            ts_ms: Some(ts),
        };
        if let Some(output) = result.filter(|_| ty == "tool") {
            let result = EventInput {
                event_type: "tool_result".into(),
                role: "tool".into(),
                content: content(output),
                dedupe_key: Some(format!("{key}:result")),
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
pub async fn run(client: &Client, src: &str, limit: usize, dry: bool) -> Result<Value> {
    let c = &client.config;
    let home = dirs::home_dir().context("home unavailable")?;
    let progress = c.state("backfill-state.json");
    let mut count = 0;
    for (source, rel) in [
        ("claude", ".claude/projects"),
        ("codex", ".codex/sessions"),
        ("pi", ".pi"),
        ("antigravity", ".gemini/antigravity-cli/brain"),
        ("opencode", ".local/share/opencode/opencode.db"),
    ] {
        if (src != "all" && src != source) || count >= limit {
            continue;
        }
        let root = home.join(rel);
        if !root.try_exists()? {
            continue;
        }
        if source == "opencode" {
            count += opencode(c, &root, &progress, limit - count, dry)?;
            continue;
        }
        for entry in WalkDir::new(root)
            .sort_by_file_name()
            .into_iter()
            .filter_entry(|e| !matches!(e.file_name().to_str(), Some("node_modules" | ".git")))
        {
            if count >= limit {
                break;
            }
            let entry = entry?;
            let path: PathBuf = entry.into_path();
            if path.extension().is_none_or(|e| e != "jsonl") || !path.is_file() {
                continue;
            }
            if source == "antigravity" && !path.ends_with(".system_generated/logs/transcript.jsonl")
            {
                continue;
            }
            count += tail(c, source, &path, None, &progress, limit - count, dry)?;
        }
    }
    if !dry {
        client.spool_flush().await?;
    }
    Ok(json!({"records":count,"dry_run":dry}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_event_messages_keep_the_original_speaker_and_text() {
        let mut session = SessionUpsert {
            session_id: "s".into(),
            agent: "codex".into(),
            ..Default::default()
        };
        for (kind, role) in [("agent_message", "assistant"), ("user_message", "user")] {
            let v = json!({"type":"event_msg","payload":{"type":kind,"message":"two\nlines"}});
            let events = parse_record(&mut session, &v, "line");
            assert_eq!(events[0].role, role);
            assert_eq!(events[0].event_type, format!("{role}_message"));
            assert_eq!(events[0].content, "two\nlines");
            assert_eq!(events[0].metadata, v);
        }
    }
}
