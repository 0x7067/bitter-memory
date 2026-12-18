//! Cursor stores session settings (including encryption keys) next to messages.
//! Only copy whitelisted message fields, never raw store metadata.
use super::*;
use rusqlite::OptionalExtension;

pub(super) fn import(
    c: &Config,
    home: &Path,
    progress: &Path,
    limit: usize,
    dry: bool,
) -> Result<usize> {
    let mut count = 0;
    let mut failures = vec![];
    for rel in [
        ".cursor/acp-sessions",
        ".cursor/chats",
        ".cursor/projects",
        "Library/Application Support/Cursor/User/globalStorage/state.vscdb",
        ".config/Cursor/User/globalStorage/state.vscdb",
        "AppData/Roaming/Cursor/User/globalStorage/state.vscdb",
    ] {
        if count >= limit {
            break;
        }
        let root = home.join(rel);
        match root.try_exists() {
            Ok(false) => continue,
            Err(e) => {
                failures.push(format!("{}: {e}", root.display()));
                continue;
            }
            Ok(true) => {}
        }
        for item in WalkDir::new(&root).sort_by_file_name() {
            if count >= limit {
                break;
            }
            let item = match item {
                Ok(entry) => entry,
                Err(e) => {
                    failures.push(e.to_string());
                    continue;
                }
            };
            if !item.file_type().is_file() {
                continue;
            }
            let path = item.path();
            let result = if path == root && rel.ends_with("state.vscdb") {
                database(c, path, progress, limit - count, dry, true)
            } else if rel == ".cursor/projects" {
                if path.extension().is_none_or(|ext| ext != "jsonl")
                    || path
                        .strip_prefix(&root)?
                        .components()
                        .nth(1)
                        .is_none_or(|part| part.as_os_str() != "agent-transcripts")
                {
                    continue;
                }
                tail(c, "cursor", path, None, progress, limit - count, dry)
            } else if item.file_name() == "store.db" {
                database(c, path, progress, limit - count, dry, false)
            } else {
                continue;
            };
            match result {
                Ok(n) => count += n,
                Err(e) => failures.push(format!("{}: {e:#}", path.display())),
            }
        }
    }
    if !failures.is_empty() {
        anyhow::bail!(
            "{} Cursor import error(s), first: {}",
            failures.len(),
            failures[0]
        );
    }
    Ok(count)
}

fn cli_session(path: &Path, db: &Connection) -> Result<SessionUpsert> {
    let raw: Option<String> = db
        .query_row("SELECT value FROM meta WHERE key='0'", [], |r| r.get(0))
        .optional()?;
    let meta: Value = match raw {
        Some(s) => serde_json::from_slice(&hex::decode(&s).unwrap_or_else(|_| s.into_bytes()))?,
        None => Value::Null,
    };
    let sidecar = path.with_file_name("meta.json");
    let mut cwd = field(&meta, &["cwd"]).to_owned();
    if sidecar.try_exists()? {
        let info: Value = serde_json::from_slice(&fs::read(sidecar)?)?;
        if let Some(dir) = info["cwd"].as_str() {
            cwd = dir.to_owned();
        }
    }
    Ok(SessionUpsert {
        session_id: meta["agentId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .or_else(|| path.parent()?.file_name()?.to_str())
            .context("missing Cursor session id")?
            .to_owned(),
        project: project(&cwd),
        cwd,
        title: field(&meta, &["name"]).into(),
        started_at: timestamp(&meta["createdAt"]),
        ..Default::default()
    })
}

fn database(
    c: &Config,
    path: &Path,
    progress: &Path,
    limit: usize,
    dry: bool,
    desktop: bool,
) -> Result<usize> {
    let _guard = checkpoint_lock(progress, dry)?;
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut session = if desktop {
        if !db.table_exists(None, "cursorDiskKV")? {
            return Ok(0);
        }
        SessionUpsert::default()
    } else {
        cli_session(path, &db)?
    };
    session.host = c.host.clone();
    session.agent = "cursor".into();
    let fallback_ts = file_mtime_ms(&fs::metadata(path)?);
    // Bubbles can be updated in place. Track content per source key instead of
    // assuming an append-only rowid. Isolate this index from other importers.
    let index = progress.with_extension(format!(
        "cursor-{}.json",
        digest(path.to_string_lossy().as_bytes())
    ));
    let mut seen: BTreeMap<String, String> = if index.try_exists()? {
        serde_json::from_slice(&fs::read(&index)?)?
    } else {
        BTreeMap::new()
    };
    let mut stmt = db.prepare(if desktop {
        "SELECT key, CAST(value AS BLOB) FROM cursorDiskKV WHERE key GLOB 'bubbleId:*' ORDER BY rowid"
    } else {
        "SELECT id, data FROM blobs WHERE substr(CAST(data AS BLOB),1,1)=x'7b' ORDER BY rowid"
    })?;
    let mut rows = stmt.query([])?;
    let mut count = 0;
    let mut batch = Batch::default();
    let mut bytes = 0;
    while count < limit {
        let Some(row) = rows.next()? else { break };
        let key: String = row.get(0)?;
        let raw = row.get_ref(1)?.as_bytes()?;
        let fingerprint = digest(raw);
        if seen.get(&key) == Some(&fingerprint) {
            continue;
        }
        let v: Value = serde_json::from_slice(raw)?;
        let (role, content) = if desktop {
            let Some(("bubbleId", id, _)) = key
                .split_once(':')
                .and_then(|(kind, rest)| rest.split_once(':').map(|(id, msg)| (kind, id, msg)))
            else {
                continue;
            };
            if id.is_empty() {
                continue;
            }
            session.session_id = id.into();
            session.started_at = None;
            let role = match v["type"].as_i64() {
                Some(1) => "user",
                Some(2) => "assistant",
                _ => "system",
            };
            (role, &v["text"])
        } else {
            (field(&v, &["role"]), &v["content"])
        };
        if role.is_empty() || content.is_null() {
            continue;
        }
        let ts = timestamp(&v["createdAt"])
            .or_else(|| timestamp(&v["timestamp"]))
            .or(session.started_at)
            .or(fallback_ts);
        let record = json!({"role":role,"content":content,"ts_ms":ts,"cursor_key":key,"usage":v.get("usage")});
        let mut events = parse_record(&mut session, &record, &key);
        crate::usage::snapshot_usage(&mut events, "cursor", &key);
        batch.events.extend(events);
        batch.sessions.push(session.clone());
        seen.insert(key, fingerprint);
        count += 1;
        bytes += raw.len();
        if batch.events.len() >= 64 || bytes >= 1024 * 1024 {
            if !dry {
                spool_append(c, batch)?;
            }
            batch = Batch::default();
            bytes = 0;
        }
    }
    if !dry && count > 0 {
        if !batch.events.is_empty() {
            spool_append(c, batch)?;
        }
        atomic(&index, |file| Ok(serde_json::to_writer(file, &seen)?))?;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corrupt_store_does_not_block_later_store() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();
        let c = Config {
            spool_dir: home.join("spool"),
            ..Default::default()
        };
        let progress = home.join("progress.json");
        let root = home.join(".cursor/acp-sessions");
        fs::create_dir_all(root.join("bad"))?;
        fs::write(root.join("bad/store.db"), b"corrupt file")?;
        fs::create_dir_all(root.join("good"))?;
        let db = Connection::open(root.join("good/store.db"))?;
        db.execute_batch(
            r#"
            CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
            CREATE TABLE blobs(id TEXT PRIMARY KEY, data BLOB);
            INSERT INTO blobs VALUES('b','{"role":"user","content":"later store"}');
        "#,
        )?;
        let err = import(&c, home, &progress, 1, false).unwrap_err();
        assert!(err.to_string().contains("bad"));
        let file = fs::read_dir(&c.spool_dir)?.next().unwrap()?.path();
        assert!(fs::read_to_string(file)?.contains("later store"));
        fs::write(root.join("bad/store.db"), b"")?;
        let repaired = Connection::open(root.join("bad/store.db"))?;
        repaired.execute_batch("CREATE TABLE meta(key,value);CREATE TABLE blobs(id,data)")?;
        assert_eq!(import(&c, home, &progress, 1, false)?, 0);
        Ok(())
    }
    #[test]
    fn imports_only_messages_and_resumes_updated_bubbles() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let home = temp.path();
        let c = Config {
            spool_dir: home.join("spool"),
            ..Default::default()
        };
        let progress = home.join("progress.json");
        let acp = home.join(".cursor/acp-sessions/example");
        fs::create_dir_all(&acp)?;
        fs::write(acp.join("meta.json"), r#"{"cwd":"/tmp/alpha"}"#)?;
        let cli = Connection::open(acp.join("store.db"))?;
        cli.execute_batch(r#"
            CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
            INSERT INTO meta VALUES('0',hex('{"agentId":"abc","createdAt":1780000000000,"blobEncryptionKey":"PRIVATE"}'));
            CREATE TABLE blobs(id TEXT PRIMARY KEY, data BLOB);
            INSERT INTO blobs VALUES('root',x'0a00'),('a','{"role":"user","content":"first","providerOptions":{"token":"PRIVATE"}}');
        "#)?;
        let dir = home.join(".config/Cursor/User/globalStorage");
        fs::create_dir_all(&dir)?;
        let desktop = Connection::open(dir.join("state.vscdb"))?;
        desktop.execute_batch(
            r#"
            CREATE TABLE cursorDiskKV(key TEXT PRIMARY KEY, value TEXT);
            INSERT INTO cursorDiskKV VALUES('composerData:def','{"blobEncryptionKey":"PRIVATE"}'),
                ('bubbleId:def:q','{"type":2,"text":"second","createdAt":"2026-05-01T12:00:00Z"}');
        "#,
        )?;
        let run = |limit, dry| import(&c, home, &progress, limit, dry);
        assert_eq!(run(100, true)?, 2);
        assert!(!c.spool_dir.exists());
        assert_eq!(run(1, false)?, 1);
        assert_eq!(run(100, false)?, 1);
        assert_eq!(run(100, false)?, 0);
        desktop.execute_batch(r#"UPDATE cursorDiskKV SET value='{"type":2,"text":"updated"}' WHERE key='bubbleId:def:q'"#)?;
        assert_eq!(run(100, false)?, 1);
        let out: String = fs::read_dir(&c.spool_dir)?
            .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        for needle in [
            "abc",
            "alpha",
            "1780000000000",
            "def",
            "assistant_message",
            "first",
            "second",
            "updated",
        ] {
            assert!(out.contains(needle), "missing {needle}");
        }
        assert!(!out.contains("PRIVATE"));
        Ok(())
    }
}
