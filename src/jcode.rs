//! jcode rewrites one JSON snapshot per session. A byte offset into
//! such a file is meaningless. Verify the committed message prefix on resume.
use super::*;

pub(super) fn import(
    c: &Config,
    path: &Path,
    progress: &Path,
    limit: usize,
    dry: bool,
) -> Result<usize> {
    let _guard = checkpoint_lock(progress, dry)?;
    let mut state = state(progress)?;
    let key = format!("jcode:{}", path.display());
    let file = File::open(path)?;
    let fallback_ts = file_mtime_ms(&file.metadata()?);
    // Hash before deserializing: an unchanged snapshot may be many MB.
    // A timestamp alone misses same-size rewrites on coarse filesystems.
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut BufReader::new(file), &mut bytes)?;
    let fingerprint = digest(&bytes);
    if state
        .get(&key)
        .is_some_and(|cursor| cursor.db_pos.1 == fingerprint)
    {
        return Ok(0);
    }
    let snapshot: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid jcode snapshot {}", path.display()))?;
    drop(bytes);
    let messages = snapshot["messages"]
        .as_array()
        .context("missing jcode messages")?;
    let id = field(&snapshot, &["id"]);
    anyhow::ensure!(!id.is_empty(), "missing jcode session id");
    let cwd = field(&snapshot, &["working_dir"]);
    // Whitelist session fields. Environment snapshots and system prompts
    // are not messages and can include sensitive local configuration.
    let session = SessionUpsert {
        session_id: id.into(),
        host: c.host.clone(),
        agent: "jcode".into(),
        project: project(cwd),
        cwd: cwd.into(),
        title: field(&snapshot, &["title"]).into(),
        started_at: timestamp(&snapshot["created_at"])
            .or_else(|| messages.first().and_then(|m| timestamp(&m["timestamp"])))
            .or(fallback_ts),
        metadata: Some(json!({"parent_id": snapshot["parent_id"], "model": snapshot["model"]})),
        ..Default::default()
    };
    let cursor = state.entry(key.clone()).or_default();
    let initial = digest(id);
    let mut prefix = initial.clone();
    let mut start = usize::try_from(cursor.offset)?;
    for message in messages.iter().take(start) {
        prefix = digest(prefix + &message.to_string());
    }
    if start > messages.len() || prefix != cursor.first {
        // A rewrite or compaction changed earlier messages. Stable message
        // IDs keep unchanged events idempotent even when their index shifts.
        start = 0;
        prefix = initial;
    }
    let mut count = 0;
    let mut batch = Batch::default();
    let mut bytes = 0;
    let end = messages.len().min(start.saturating_add(limit));
    for (index, message) in messages.iter().enumerate().take(end).skip(start) {
        anyhow::ensure!(
            message.is_object(),
            "invalid jcode message at index {index}"
        );
        let fallback = format!("index:{index}");
        let mid = message["id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or(&fallback);
        let raw = message.to_string();
        bytes += raw.len();
        prefix = digest(prefix + &raw);
        let mut events = parse_record(&mut session.clone(), message.clone(), mid);
        anyhow::ensure!(
            events.iter().all(|e| e.session_id == id),
            "unexpected jcode session id at index {index}"
        );
        if let Some(first) = events.first_mut() {
            if first.metadata["model"].is_null() {
                first.metadata["model"] = snapshot["model"].clone();
            }
        }
        crate::usage::snapshot_usage(&mut events, "jcode", mid);
        for (i, event) in events.iter_mut().enumerate() {
            event.ts_ms = event.ts_ms.or(session.started_at);
            let ty = field(&message["content"][i], &["type"]);
            if (event.role == "user"
                && matches!(
                    message["display_role"].as_str(),
                    Some("system" | "background_task")
                ))
                || matches!(ty, "reasoning" | "open_a_i_reasoning" | "reasoning_trace")
            {
                event.role = "system".into();
                event.event_type = "system_note".into();
            }
        }
        batch.events.extend(events);
        count += 1;
        if batch.events.len() >= 64 || bytes >= 1024 * 1024 || index + 1 == end {
            if !dry {
                batch.sessions.push(session.clone());
                spool_append(c, std::mem::take(&mut batch))?;
                let cursor = state.get_mut(&key).unwrap();
                cursor.offset = (index + 1) as u64;
                cursor.first = prefix.clone();
                cursor.db_pos.1 = if index + 1 == messages.len() {
                    fingerprint.clone()
                } else {
                    String::new()
                };
                checkpoint(progress, &state)?;
            } else {
                batch = Batch::default();
            }
            bytes = 0;
        }
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_append_rewrite_and_replay() {
        let temp = tempfile::tempdir().unwrap();
        let c = Config {
            spool_dir: temp.path().join("spool"),
            ..Default::default()
        };
        let file = temp.path().join("s.json");
        let progress = temp.path().join("progress.json");
        let mut snapshot = json!({
            "id":"s","created_at":"2026-01-01T00:00:00Z","working_dir":"/code/demo",
            "env_snapshots":[{"reason":"excluded"}],
            "messages":[
                {"id":"1","role":"user","display_role":"system","content":[{"type":"text","text":"context"}]},
                {"id":"2","role":"assistant","timestamp":"2026-01-01T00:00:01Z",
                 "token_usage":{"input_tokens":100},"content":[{"type":"tool_use","name":"list","input":{}}]}
            ]
        });
        let run = |limit, dry| import(&c, &file, &progress, limit, dry).unwrap();
        fs::write(&file, snapshot.to_string()).unwrap();
        assert_eq!(run(10, true), 2);
        assert!(!progress.exists());
        assert_eq!(run(1, false), 1);
        assert_eq!(run(10, false), 1);
        assert_eq!(run(10, false), 0);
        snapshot["messages"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"3","role":"user",
            "content":[{"type":"tool_result","content":"ok"}]}));
        fs::write(&file, snapshot.to_string()).unwrap();
        assert_eq!(run(10, false), 1);
        snapshot["messages"].as_array_mut().unwrap().remove(0);
        fs::write(&file, snapshot.to_string()).unwrap();
        assert_eq!(run(10, false), 2);
        let mut keys = std::collections::HashSet::new();
        for entry in fs::read_dir(&c.spool_dir).unwrap() {
            let raw = fs::read_to_string(entry.unwrap().path()).unwrap();
            assert!(!raw.contains("excluded"));
            for line in raw.lines() {
                let row: Value = serde_json::from_str(line).unwrap();
                if let Some(e) = row.get("event") {
                    keys.insert(e["dedupe_key"].clone());
                    match e["event_type"].as_str().unwrap() {
                        "system_note" => assert_eq!(e["role"], "system"),
                        "tool_call" => {
                            assert_eq!(e["metadata"]["token_usage"]["input_tokens"], 100);
                            assert_eq!(e["ts_ms"], 1767225601000_i64);
                        }
                        "tool_result" => assert_eq!(e["content"], "ok"),
                        _ => panic!("wrong speaker"),
                    }
                }
            }
        }
        assert_eq!(keys.len(), 3);
    }
}
