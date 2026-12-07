use crate::models::*;
use anyhow::{bail, ensure, Context, Result};
use rusqlite::{
    params, types::ValueRef, Connection, OpenFlags, OptionalExtension, TransactionBehavior,
};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// Reserve space for the fixed envelope, including a maximum-width cursor.
const CACHE_PAYLOAD_BYTES: usize = CACHE_PAGE_BYTES - 256;

fn cache_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<Result<HotCacheEntry>> {
    let refs: String = row.get(4)?;
    let refs = match serde_json::from_str(&refs) {
        Ok(refs) => refs,
        Err(err) => return Ok(Err(err.into())),
    };
    Ok(Ok(HotCacheEntry {
        id: row.get(0)?,
        scope: row.get(1)?,
        key: row.get(2)?,
        value: row.get(3)?,
        refs,
        evidence_at: row.get(5)?,
        expires_at: row.get(6)?,
        access_count: row.get(7)?,
    }))
}

#[derive(Clone)]
pub struct Db(pub PathBuf);
impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(path)?;
        }
        let db = Self(path.into());
        let mut c = db.conn()?;
        let version: i64 = c.query_row("pragma user_version", [], |r| r.get(0))?;
        if version < 2 {
            let mut lock_name = path.as_os_str().to_owned();
            lock_name.push(".migrate.lock");
            let _migration = crate::client::lock(Path::new(&lock_name), true)?;
            c.pragma_update(None, "journal_mode", "WAL")?;
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let version: i64 = tx.query_row("pragma user_version", [], |r| r.get(0))?;
            if version == 0 {
                tx.execute_batch(include_str!("schema.sql"))?;
                tx.pragma_update(None, "user_version", 2)?;
            } else if version == 1 {
                tx.execute_batch(
                    "ALTER TABLE hot_cache ADD COLUMN evidence_at INTEGER NOT NULL DEFAULT 0;
                     UPDATE hot_cache
                     SET evidence_at = COALESCE(
                         (SELECT MIN(hot_cache.created_at, MAX(e.ts_ms))
                          FROM json_each(hot_cache.refs_json) r
                          JOIN events e
                            ON e.session_id = json_extract(r.value, '$.session_id')
                           AND e.seq BETWEEN json_extract(r.value, '$.from_seq') AND json_extract(r.value, '$.to_seq')),
                         created_at
                     )
                     WHERE evidence_at = 0;
                     UPDATE hot_cache
                     SET updated_at = created_at
                     WHERE invalidated_at IS NOT NULL AND updated_at = invalidated_at;
                     CREATE VIEW IF NOT EXISTS active_hot_cache AS
                     SELECT id, scope, key, value, refs_json, access_count, last_accessed_at,
                            created_at, updated_at, evidence_at, expires_at, source
                     FROM hot_cache
                     WHERE invalidated_at IS NULL
                       AND (expires_at IS NULL OR expires_at > CAST(strftime('%s','now') AS INTEGER) * 1000);
                     CREATE INDEX IF NOT EXISTS active_cache_order
                     ON hot_cache(scope, evidence_at DESC, id DESC) WHERE invalidated_at IS NULL;",
                )?;
                tx.pragma_update(None, "user_version", 2)?;
            }
            tx.commit()?;
        }
        ensure!(
            c.query_row("pragma user_version", [], |r| r.get::<_, i64>(0))? == 2,
            "unsupported database schema"
        );
        Ok(db)
    }
    pub fn conn(&self) -> Result<Connection> {
        let c = Connection::open(&self.0)?;
        c.busy_timeout(Duration::from_secs(5))?;
        c.pragma_update(None, "foreign_keys", true)?;
        c.pragma_update(None, "synchronous", "NORMAL")?;
        c.pragma_update(None, "temp_store", "MEMORY")?;
        Ok(c)
    }
    pub fn ingest(&self, b: Batch) -> Result<Value> {
        let mut c = self.conn()?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut inserted = 0;
        let ts_now = now();
        let mut known_sessions = std::collections::HashSet::with_capacity(b.sessions.len());
        for s in b.sessions {
            ensure!(!s.session_id.is_empty(), "missing session_id");
            known_sessions.insert(s.session_id.clone());
            tx.execute("INSERT INTO sessions(session_id,host,agent,project,cwd,branch,title,started_at,last_event_at,updated_at,tags_json,metadata_json) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8,?9,coalesce(?10,'[]'),coalesce(?11,'{}')) ON CONFLICT(session_id) DO UPDATE SET host=coalesce(nullif(excluded.host,''),host),agent=coalesce(nullif(excluded.agent,''),agent),project=coalesce(nullif(excluded.project,''),project),cwd=coalesce(nullif(excluded.cwd,''),cwd),branch=coalesce(nullif(excluded.branch,''),branch),title=coalesce(nullif(excluded.title,''),title),started_at=min(started_at,excluded.started_at),updated_at=excluded.updated_at,tags_json=coalesce(?10,tags_json),metadata_json=coalesce(?11,metadata_json)",params![s.session_id,s.host,s.agent,s.project,s.cwd,s.branch,s.title,s.started_at.unwrap_or(ts_now),ts_now,s.tags.map(|v|json!(v).to_string()),s.metadata.map(|v|v.to_string())])?;
        }
        struct SessionDelta {
            last_seq: i64,
            events: i64,
            turns: i64,
            min_ts: i64,
            max_ts: i64,
        }
        let mut deltas: std::collections::HashMap<String, SessionDelta> =
            std::collections::HashMap::new();
        {
            let mut check_dedupe =
                tx.prepare_cached("SELECT session_id FROM events WHERE dedupe_key=?")?;
            let mut ensure_session = tx.prepare_cached(
                "INSERT INTO sessions(session_id,agent,host,started_at,last_event_at,updated_at) VALUES(?1,'','',?2,?2,?2) ON CONFLICT DO NOTHING",
            )?;
            let mut max_seq_stmt =
                tx.prepare_cached("SELECT coalesce(max(seq),0) FROM events WHERE session_id=?")?;
            let mut insert_event = tx.prepare_cached(
                "INSERT INTO events(session_id,seq,dedupe_key,ts_ms,event_type,role,tool_name,content,metadata_json) VALUES(?,?,?,?,?,?,?,?,?)",
            )?;
            for e in b.events {
                ensure!(
                    !e.session_id.is_empty() && EVENT_TYPES.contains(&e.event_type.as_str()),
                    "invalid session or event type"
                );
                if let Some(key) = &e.dedupe_key {
                    ensure!(!key.is_empty(), "empty dedupe_key");
                    if let Some(owner) = check_dedupe
                        .query_row([key], |r| r.get::<_, String>(0))
                        .optional()?
                    {
                        ensure!(
                            owner == e.session_id,
                            "dedupe key belongs to another session"
                        );
                        continue;
                    }
                }
                let ts = e.ts_ms.unwrap_or(ts_now);
                if known_sessions.insert(e.session_id.clone()) {
                    ensure_session.execute(params![e.session_id, ts])?;
                }
                let delta = match deltas.get_mut(&e.session_id) {
                    Some(d) => d,
                    None => {
                        let last: i64 = max_seq_stmt.query_row([&e.session_id], |r| r.get(0))?;
                        deltas.entry(e.session_id.clone()).or_insert(SessionDelta {
                            last_seq: last,
                            events: 0,
                            turns: 0,
                            min_ts: ts,
                            max_ts: ts,
                        })
                    }
                };
                let seq = e.seq.unwrap_or(
                    delta
                        .last_seq
                        .checked_add(1)
                        .context("sequence exhausted")?,
                );
                ensure!(seq > delta.last_seq, "sequence must advance");
                insert_event.execute(params![
                    e.session_id,
                    seq,
                    e.dedupe_key,
                    ts,
                    e.event_type,
                    e.role,
                    e.tool_name,
                    e.content,
                    e.metadata.to_string()
                ])?;
                delta.last_seq = seq;
                delta.events += 1;
                if e.event_type == "user_message" {
                    delta.turns += 1;
                }
                delta.min_ts = delta.min_ts.min(ts);
                delta.max_ts = delta.max_ts.max(ts);
                inserted += 1;
            }
        }
        {
            let mut update_session = tx.prepare_cached(
                "UPDATE sessions SET event_count=event_count+?1,turn_count=turn_count+?2,started_at=min(started_at,?3),last_event_at=CASE WHEN event_count=0 THEN ?4 ELSE max(last_event_at,?4) END,updated_at=?5 WHERE session_id=?6",
            )?;
            for (session_id, d) in deltas {
                update_session.execute(params![
                    d.events, d.turns, d.min_ts, d.max_ts, ts_now, session_id
                ])?;
            }
        }
        tx.commit()?;
        Ok(json!({"inserted":inserted}))
    }
    pub fn tool(&self, name: &str, a: Value) -> Result<Value> {
        macro_rules! arg {
            () => {
                serde_json::from_value(a)?
            };
        }
        if name == "sessions_query" {
            return self.query(arg!());
        }
        let mut c = self.conn()?;
        match name {
            "memory_describe" | "describe" => {
                let schema=objects(&c,"SELECT name,sql FROM sqlite_schema WHERE (type='table' AND (name IN ('sessions','events','episodes','hot_cache') OR name LIKE '%_fts')) OR (type='view' AND name='active_hot_cache')",[])?;
                Ok(
                    json!({"schema":schema,"event_types":EVENT_TYPES,"counts": Self::stats(&c)?,"fleet":objects(&c,"SELECT agent,host,project,count(*) AS sessions FROM sessions GROUP BY agent,host,project ORDER BY sessions DESC LIMIT 200",[])?, "samples":objects(&c,"SELECT session_id,seq,event_type,substr(content,1,200) AS content FROM events ORDER BY id DESC LIMIT 3",[])?}),
                )
            }
            "sessions_list" => {
                let p: List = arg!();
                Ok(json!(objects(&c,"SELECT * FROM sessions WHERE (?1 IS NULL OR agent=?1) AND (?2 IS NULL OR host=?2) AND (?3 IS NULL OR project=?3) AND (?4 IS NULL OR last_event_at>=?4) AND (?5 IS NULL OR started_at<=?5) ORDER BY last_event_at DESC, session_id LIMIT ?6 OFFSET ?7",params![p.agent,p.host,p.project,p.from_ts,p.to_ts,p.limit.unwrap_or(50).min(1000) as i64,i64::try_from(p.offset.unwrap_or(0))?])?))
            }
            "sessions_search" => search(&c, arg!()),
            "sessions_read" => {
                let p: Read = arg!();
                let mut remaining = p.max_chars.unwrap_or(32000).clamp(1, 256000);
                let start = p.from_seq.unwrap_or(1);
                let offset = i64::try_from(p.content_offset.unwrap_or(0))?;
                let limit = p.limit.unwrap_or(50).clamp(1, 500);
                let sql = "SELECT id,seq,session_id,
                    substr(content,1+CASE seq WHEN ?2 THEN ?5 ELSE 0 END,?6),
                    event_type,role,tool_name,ts_ms,
                    CASE WHEN ?7 AND length(metadata_json)<=?6 THEN metadata_json END,dedupe_key
                    FROM events WHERE session_id=?1 AND seq BETWEEN ?2 AND ?3 ORDER BY seq LIMIT ?4";
                let mut st = c.prepare(sql)?;
                let mut rows = st.query(params![
                    p.session_id,
                    start,
                    p.to_seq.unwrap_or(i64::MAX),
                    (limit + 1) as i64,
                    offset,
                    (remaining + 1) as i64,
                    p.include_metadata.unwrap_or(false)
                ])?;
                let mut events = vec![];
                let mut next = None;
                while let Some(r) = rows.next()? {
                    let seq: i64 = r.get(1)?;
                    let begin = if seq == start { offset } else { 0 };
                    if events.len() == limit || remaining == 0 {
                        next = Some(json!({"from_seq":seq,"content_offset":begin}));
                        break;
                    }
                    let mut text: String = r.get(3)?;
                    if let Some((idx, _)) = text.char_indices().nth(remaining) {
                        text.truncate(idx);
                        next =
                            Some(json!({"from_seq":seq,"content_offset":begin+remaining as i64}));
                    }
                    remaining -= text.chars().count();
                    let metadata_json: Option<String> = r.get(8)?;
                    let metadata_json = metadata_json.filter(|s| s.chars().count() <= remaining);
                    if let Some(s) = &metadata_json {
                        remaining -= s.chars().count()
                    }
                    events.push(EventRecord {
                        id: r.get(0)?,
                        seq,
                        session_id: r.get(2)?,
                        content: text,
                        event_type: r.get(4)?,
                        role: r.get(5)?,
                        tool_name: r.get(6)?,
                        ts_ms: r.get(7)?,
                        metadata_json,
                        dedupe_key: r.get(9)?,
                    });
                    if next.is_some() {
                        break;
                    }
                }
                Ok(json!({"events":events,"truncated":next.is_some(),"next":next}))
            }
            "cache_get" => {
                let p: Get = arg!();
                Self::cache(&mut c, p)
            }
            "cache_set" => {
                let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let id = set_cache(&tx, arg!(), "agent")?;
                tx.commit()?;
                Ok(json!({"id":id}))
            }
            "cache_invalidate" => {
                let count = invalidate(&c, arg!())?;
                Ok(json!({"invalidated":count}))
            }
            _ => bail!("unknown tool {name}"),
        }
    }
    pub fn stats(c: &Connection) -> Result<Value> {
        Ok(objects(c,"SELECT (SELECT count(*) FROM events) events,(SELECT count(*) FROM sessions) sessions,(SELECT count(*) FROM episodes) episodes,(SELECT count(*) FROM sessions WHERE summary_through_seq>0) summarized_sessions,(SELECT count(*) FROM hot_cache WHERE invalidated_at IS NULL AND (expires_at IS NULL OR expires_at>?)) active_cache",[now()])?.remove(0))
    }
    fn cache(c: &mut Connection, p: Get) -> Result<Value> {
        let scope = p.scope.unwrap_or_else(|| {
            p.project
                .map(|v| format!("project:{v}"))
                .unwrap_or_else(|| "global".into())
        });
        let start = match p.cursor {
            None => (2, i64::MAX, i64::MAX),
            Some(cursor) => {
                let mut parts = cursor.split(':');
                let priority = match parts.next() {
                    Some("0") => 0,
                    Some("1") => 1,
                    _ => bail!("invalid cache cursor"),
                };
                let evidence_at: i64 = parts
                    .next()
                    .context("invalid cache cursor")?
                    .parse()
                    .context("invalid cache cursor")?;
                let id: i64 = parts
                    .next()
                    .context("invalid cache cursor")?
                    .parse()
                    .context("invalid cache cursor")?;
                ensure!(parts.next().is_none() && id > 0, "invalid cache cursor");
                (priority, evidence_at, id)
            }
        };
        let limit = p.limit.unwrap_or(10).clamp(1, 50);
        let ts = now();
        let mut entries = Vec::new();
        let mut skipped_oversized = 0;
        let mut last = None;
        let mut has_more = false;
        {
            let mut list = c.prepare(
                "SELECT source='agent' AS pinned, evidence_at, id,
                        length(CAST(scope||key||value||refs_json AS BLOB))
                 FROM hot_cache WHERE scope IN ('global',?1) AND invalidated_at IS NULL
                   AND (expires_at IS NULL OR expires_at>?2)
                   AND (?3 IS NULL OR key=?3) AND (?4 IS NULL OR instr(key,?4)=1)
                   AND (source='agent',evidence_at,id)<(?5,?6,?7)
                 ORDER BY pinned DESC,evidence_at DESC,id DESC LIMIT ?8",
            )?;
            let mut rows = list.query(params![
                scope,
                ts,
                p.key,
                p.prefix,
                start.0,
                start.1,
                start.2,
                limit as i64 + 1
            ])?;
            let mut get = c.prepare("SELECT id,scope,key,value,refs_json,evidence_at,expires_at,access_count FROM hot_cache WHERE id=?")?;
            let mut bytes = 0;
            let mut examined = 0;
            while let Some(row) = rows.next()? {
                if examined == limit {
                    has_more = true;
                    break;
                }
                let (priority, evidence_at, id, raw_bytes): (i64, i64, i64, i64) =
                    (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?);
                if raw_bytes > CACHE_PAYLOAD_BYTES as i64 {
                    skipped_oversized += 1;
                } else {
                    let mut entry = get.query_row([id], cache_entry)??;
                    entry.access_count = entry.access_count.saturating_add(1);
                    let size = serde_json::to_vec(&entry)?.len() + 1;
                    if size > CACHE_PAYLOAD_BYTES {
                        skipped_oversized += 1;
                    } else if bytes + size > CACHE_PAYLOAD_BYTES {
                        has_more = true;
                        break;
                    } else {
                        bytes += size;
                        entries.push(entry);
                    }
                }
                examined += 1;
                last = Some((priority, evidence_at, id));
            }
        }
        if !entries.is_empty() {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            {
                let mut touch = tx.prepare_cached(
                    "UPDATE hot_cache SET access_count=access_count+1,last_accessed_at=?1 WHERE id=?2",
                )?;
                for e in &entries {
                    touch.execute(params![ts, e.id])?;
                }
            }
            tx.commit()?;
        }
        let next_cursor = last
            .filter(|_| has_more)
            .map(|(priority, evidence_at, id)| format!("{priority}:{evidence_at}:{id}"));
        Ok(
            json!({"entries":entries,"truncated":has_more || skipped_oversized > 0,
                  "next_cursor":next_cursor,"skipped_oversized":skipped_oversized}),
        )
    }
    #[cfg(test)]
    fn render_l0_context(&self, project: &str, max_chars: usize) -> Result<String> {
        let entries = self.l0_entries(project, max_chars)?;
        Ok(render_l0_entries(&entries, now(), max_chars))
    }
    pub(crate) fn l0_entries(&self, project: &str, max_chars: usize) -> Result<Vec<L0Entry>> {
        Ok(self.sample_l0(project, max_chars)?.1)
    }
    pub(crate) fn sample_l0(&self, project: &str, max_chars: usize) -> Result<(i64, Vec<L0Entry>)> {
        let scope = if project.is_empty() {
            "global".to_string()
        } else {
            format!("project:{project}")
        };
        let c = self.conn()?;
        let mut stmt = c.prepare(
            "SELECT id,scope,key,value,refs_json,evidence_at,expires_at,access_count FROM hot_cache
             WHERE scope IN ('global',?1) AND invalidated_at IS NULL
               AND (expires_at IS NULL OR expires_at>?2)
               AND length(CAST(scope||key||value||refs_json AS BLOB))<=?3
             ORDER BY (source='agent') DESC,(scope=?1) DESC,evidence_at DESC,id DESC LIMIT 256",
        )?;
        let sampled_at_ms = now();
        let mut entries = stmt.query_map(
            params![scope, sampled_at_ms, CACHE_PAYLOAD_BYTES as i64],
            cache_entry,
        )?;
        let mut out = Vec::new();
        let mut left = max_chars;
        while left > 0 {
            let Some(e) = entries.next() else { break };
            let e = e??;
            let date = (e.evidence_at > 0)
                .then(|| chrono::DateTime::from_timestamp_millis(e.evidence_at))
                .flatten()
                .map(|dt| format!(" ({})", dt.format("%Y-%m-%d")))
                .unwrap_or_default();
            let line = format!(
                "{} / {}{}: {} [{}]\n",
                e.scope,
                e.key,
                date,
                e.value,
                e.refs
                    .iter()
                    .map(|r| format!("{}:{}-{}", r.session_id, r.from_seq, r.to_seq))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            let len = line.chars().count();
            if len <= left {
                out.push(L0Entry {
                    text: line,
                    expires_at: e.expires_at,
                });
                left -= len
            }
        }
        Ok((sampled_at_ms, out))
    }
    fn query(&self, p: Query) -> Result<Value> {
        use rusqlite::{
            fallible_iterator::FallibleIterator,
            hooks::{AuthAction::*, AuthContext, Authorization::*},
            limits::Limit::*,
        };
        let mut c = Connection::open_with_flags(&self.0, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        c.busy_timeout(Duration::from_millis(250))?;
        c.set_limit(SQLITE_LIMIT_LENGTH, 1024 * 1024)?;
        c.set_limit(SQLITE_LIMIT_SQL_LENGTH, 65536)?;
        c.set_limit(SQLITE_LIMIT_COLUMN, 128)?;
        c.set_limit(SQLITE_LIMIT_VDBE_OP, 100000)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        c.progress_handler(1000, Some(move || Instant::now() >= deadline))?;
        // Installing a new authorizer invalidates SQLite's prepared FTS statements.
        // Switch policy in place after initializing the three fixed virtual tables.
        let initializing = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let preparing = initializing.clone();
        c.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
            _ if preparing.load(std::sync::atomic::Ordering::Relaxed) => Allow,
            Select | Recursive => Allow,
            Read { table_name, .. } if !table_name.to_ascii_lowercase().starts_with("pragma_") => {
                Allow
            }
            Function { function_name }
                if !matches!(
                    function_name.to_ascii_lowercase().as_str(),
                    "load_extension" | "writefile" | "readfile" | "fts3_tokenizer" | "fts5"
                ) =>
            {
                Allow
            }
            _ => Deny,
        }))?;
        // Initialize FTS modules before restricting schema inspection inside SQLite.
        c.execute_batch("BEGIN")?;
        for table in ["events_fts", "episodes_fts", "sessions_fts"] {
            c.query_row(
                &format!(
                    "SELECT EXISTS(SELECT 1 FROM {table} WHERE {table} MATCH 'bminitialization')"
                ),
                [],
                |r| r.get::<_, bool>(0),
            )?;
        }
        initializing.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut batch = rusqlite::Batch::new(&c, &p.sql);
        let mut st = batch.next()?.context("expected SELECT")?;
        ensure!(
            batch.next()?.is_none() && st.readonly() && st.column_count() > 0,
            "expected one read-only query"
        );
        let columns: Vec<_> = st.column_names().map(ToString::to_string).collect();
        let mut result = QueryResult {
            columns,
            rows: vec![],
            truncated: false,
        };
        let mut bytes = serde_json::to_vec(&result)?.len();
        ensure!(bytes <= 65536, "column names exceed byte limit");
        let mut rows = st.query([])?;
        let limit = p.limit.unwrap_or(200).min(1000);
        while let Some(row) = rows.next()? {
            if result.rows.len() >= limit {
                result.truncated = true;
                break;
            }
            let mut vals = vec![];
            for i in 0..result.columns.len() {
                let v = cell(row.get_ref(i)?);
                bytes += serde_json::to_vec(&v)?.len() + 1;
                if bytes + 2 > 65536 {
                    result.truncated = true;
                    break;
                }
                vals.push(v)
            }
            if result.truncated {
                break;
            }
            bytes += 2;
            result.rows.push(vals);
        }
        Ok(serde_json::to_value(result)?)
    }
}
fn cell(v: ValueRef<'_>) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => json!(f),
        ValueRef::Text(s) => json!(String::from_utf8_lossy(s)),
        ValueRef::Blob(b) => json!({"hex":hex::encode(b)}),
    }
}
pub fn objects(c: &Connection, sql: &str, p: impl rusqlite::Params) -> Result<Vec<Value>> {
    let mut st = c.prepare(sql)?;
    let names: Vec<String> = st.column_names().map(ToString::to_string).collect();
    let mut rows = st.query(p)?;
    let mut out = vec![];
    while let Some(r) = rows.next()? {
        let mut obj = serde_json::Map::new();
        for (i, n) in names.iter().enumerate() {
            obj.insert(n.clone(), cell(r.get_ref(i)?));
        }
        out.push(Value::Object(obj))
    }
    Ok(out)
}
fn search(c: &Connection, p: Search) -> Result<Value> {
    let sql = match p.layer.unwrap_or_default() {
        Layer::Events => "SELECT e.session_id,e.seq,e.event_type,e.role,e.ts_ms,s.agent,s.project,s.host,snippet(events_fts,0,'[',']','…',24) snippet,events_fts.rank rank FROM events_fts JOIN events e ON e.id=events_fts.rowid JOIN sessions s USING(session_id) WHERE events_fts MATCH ?1 AND (?2 IS NULL OR s.project=?2) AND (?3 IS NULL OR s.agent=?3) AND (?4 IS NULL OR s.host=?4) AND (?5 IS NULL OR e.ts_ms>=?5) AND (?6 IS NULL OR e.ts_ms<=?6) ORDER BY events_fts.rank LIMIT ?7",
        Layer::Episodes => "SELECT e.*,s.agent,s.project,s.host,snippet(episodes_fts,-1,'[',']','…',24) snippet,episodes_fts.rank rank FROM episodes_fts JOIN episodes e ON e.id=episodes_fts.rowid JOIN sessions s USING(session_id) WHERE episodes_fts MATCH ?1 AND (?2 IS NULL OR s.project=?2) AND (?3 IS NULL OR s.agent=?3) AND (?4 IS NULL OR s.host=?4) AND (?5 IS NULL OR s.last_event_at>=?5) AND (?6 IS NULL OR s.started_at<=?6) ORDER BY episodes_fts.rank LIMIT ?7",
        Layer::Sessions => "SELECT s.*,snippet(sessions_fts,-1,'[',']','…',24) snippet,sessions_fts.rank rank FROM sessions_fts JOIN sessions s ON s.rowid=sessions_fts.rowid WHERE sessions_fts MATCH ?1 AND (?2 IS NULL OR s.project=?2) AND (?3 IS NULL OR s.agent=?3) AND (?4 IS NULL OR s.host=?4) AND (?5 IS NULL OR s.last_event_at>=?5) AND (?6 IS NULL OR s.started_at<=?6) ORDER BY sessions_fts.rank LIMIT ?7",
    };
    let limit = p.limit.unwrap_or(30).min(500) as i64;
    let run = |q: &str| {
        objects(
            c,
            sql,
            params![q, p.project, p.agent, p.host, p.from_ts, p.to_ts, limit],
        )
    };
    let hits = match run(&p.query) {
        Ok(v) => v,
        Err(_) => {
            let safe = p
                .query
                .split(|c: char| !c.is_alphanumeric())
                .filter(|s| !s.is_empty())
                .take(64)
                .map(|s| format!("\"{s}\""))
                .collect::<Vec<_>>()
                .join(" ");
            if safe.is_empty() {
                vec![]
            } else {
                run(&safe)?
            }
        }
    };
    Ok(json!(hits))
}
pub fn set_cache(c: &Connection, p: Set, source: &str) -> Result<i64> {
    ensure!(
        p.scope == "global"
            || p.scope
                .strip_prefix("project:")
                .is_some_and(|s| !s.is_empty()),
        "invalid scope"
    );
    ensure!(
        !p.refs.is_empty() && !p.key.trim().is_empty() && !p.value.trim().is_empty(),
        "key, value and refs required"
    );
    let ts = now();
    let mut evidence_at: Option<i64> = None;
    for r in &p.refs {
        ensure!(
            r.from_seq > 0 && r.to_seq >= r.from_seq,
            "invalid citation range"
        );
        let (count, max_ts): (i64, Option<i64>) = c.query_row(
            "SELECT count(*), max(ts_ms) FROM events WHERE session_id=? AND seq BETWEEN ? AND ?",
            params![r.session_id, r.from_seq, r.to_seq],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        ensure!(
            count == r.to_seq - r.from_seq + 1,
            "citation must refer to existing events"
        );
        if let Some(t) = max_ts {
            let clamped = t.min(ts);
            evidence_at = Some(evidence_at.map_or(clamped, |prev| prev.max(clamped)));
        }
    }
    let evidence_at = evidence_at.unwrap_or(ts);
    let expiry = p
        .ttl_seconds
        .map(|s| {
            ensure!(s >= 0, "negative TTL");
            s.checked_mul(1000)
                .and_then(|v| ts.checked_add(v))
                .context("TTL overflow")
        })
        .transpose()?;
    c.execute("UPDATE hot_cache SET invalidated_at=?1,invalidation_reason='superseded' WHERE scope=?2 AND key=?3 AND invalidated_at IS NULL",params![ts,p.scope,p.key])?;
    c.execute("INSERT INTO hot_cache(scope,key,value,refs_json,last_accessed_at,created_at,updated_at,evidence_at,expires_at,source) VALUES(?1,?2,?3,?4,?5,?5,?5,?6,?7,?8)",params![p.scope,p.key,p.value,serde_json::to_string(&p.refs)?,ts,evidence_at,expiry,source])?;
    Ok(c.last_insert_rowid())
}
pub fn invalidate(c: &Connection, p: Invalidate) -> Result<usize> {
    Ok(c.execute("UPDATE hot_cache SET invalidated_at=?1,invalidated_by_event_id=?2,invalidation_reason=?3 WHERE scope=?4 AND key=?5 AND invalidated_at IS NULL",params![now(),p.event_id,p.reason.unwrap_or_default(),p.scope,p.key])?)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn database() -> (tempfile::TempDir, Db) {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("memory.db")).unwrap();
        (dir, db)
    }
    fn batch(events: Value) -> Batch {
        serde_json::from_value(json!({"sessions":[{"session_id":"s","agent":"claude","project":"demo","title":"memory migrations"}],"events":events})).unwrap()
    }
    fn event(key: &str, ts: i64) -> Value {
        json!({"session_id":"s","event_type":"user_message","content":"Running migrations","dedupe_key":key,"ts_ms":ts})
    }
    #[test]
    fn transactional_ingest_and_fts() {
        let (_dir, db) = database();
        let mut e = event("a", 50);
        e["seq"] = json!(4);
        let b = batch(json!([e, event("b", 20)]));
        assert_eq!(db.ingest(b.clone()).unwrap()["inserted"], 2);
        assert_eq!(db.ingest(b).unwrap()["inserted"], 0);
        let mut invalid = event("bad", 60);
        invalid["seq"] = json!(5);
        assert!(db.ingest(batch(json!([event("c", 55), invalid]))).is_err());
        let list = db
            .tool(
                "sessions_list",
                json!({"agent":"claude","host":"","project":"demo","from_ts":49,"to_ts":21}),
            )
            .unwrap();
        assert_eq!(list[0]["event_count"], 2);
        assert_eq!(list[0]["turn_count"], 2);
        assert_eq!(list[0]["last_event_at"], 50);
        for q in ["run", "run:", "\"run"] {
            assert_eq!(
                db.tool("sessions_search", json!({"query":q}))
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .len(),
                2
            )
        }
        let r = db
            .tool(
                "sessions_read",
                json!({"session_id":"s","from_seq":5,"to_seq":5}),
            )
            .unwrap();
        assert_eq!(r["events"][0]["content"], "Running migrations");
        assert_eq!(r["events"][0]["seq"], 5);
        assert_eq!(
            db.tool(
                "sessions_search",
                json!({"query":"migration","layer":"sessions"})
            )
            .unwrap()[0]["session_id"],
            "s"
        );
    }
    #[test]
    fn query_sandbox_and_limits() {
        let (_dir, db) = database();
        db.ingest(batch(json!([event("x", 1)]))).unwrap();
        for sql in [
            "delete from events",
            "pragma user_version",
            "attach ':memory:' as other",
            "create temp table x(i)",
            "select load_extension('no')",
            "select 1;select 2",
            "begin",
            "insert into events_fts(events_fts) values('rebuild')",
        ] {
            assert!(
                db.tool("sessions_query", json!({"sql":sql})).is_err(),
                "{sql}"
            )
        }
        for sql in [
            "WITH x(n) AS (SELECT 3) SELECT n FROM x",
            "EXPLAIN SELECT id FROM events",
            "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'run'",
        ] {
            assert!(
                db.tool("sessions_query", json!({"sql":sql})).is_ok(),
                "{sql}"
            )
        }
        let sql="WITH RECURSIVE x(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM x WHERE n<1002) SELECT n FROM x";
        for (input, expected) in [(Value::Null, 200), (json!(3000), 1000)] {
            let r = db
                .tool("sessions_query", json!({"sql":sql,"limit":input}))
                .unwrap();
            assert_eq!(r["rows"].as_array().unwrap().len(), expected);
            assert_eq!(r["truncated"], true)
        }
        let r = db
            .tool(
                "sessions_query",
                json!({"sql":"SELECT hex(zeroblob(40000))"}),
            )
            .unwrap();
        assert!(serde_json::to_vec(&r).unwrap().len() <= 65536);
        assert_eq!(r["truncated"], true);
        let err=db.tool("sessions_query",json!({"sql":"WITH RECURSIVE x(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM x) SELECT sum(n) FROM x"})).unwrap_err();
        assert!(err.to_string().contains("interrupt"), "{err}");
    }
    #[test]
    fn cache_pages_bound_a_flood_and_touch_only_returned_entries() {
        let (_dir, db) = database();
        db.ingest(batch(json!([event("a", 2)]))).unwrap();
        let c = db.conn().unwrap();
        c.execute_batch("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<3992)
            INSERT INTO hot_cache(scope,key,value,refs_json,last_accessed_at,created_at,updated_at,source,access_count)
            SELECT 'global','noise.'||i,'Noise','[]',1,1,1,'consolidator',1000 FROM n").unwrap();
        db.tool(
            "cache_set",
            json!({"scope":"global","key":"pin","value":"Pinned",
            "refs":[{"session_id":"s","from_seq":1,"to_seq":1}]}),
        )
        .unwrap();
        c.execute(
            "UPDATE hot_cache SET value=? WHERE key IN ('noise.3992','noise.3991','noise.3990')",
            ["🧪".repeat(1200)],
        )
        .unwrap();
        c.execute(
            "UPDATE hot_cache SET value=? WHERE key='noise.3989'",
            ["\u{1}".repeat(3000)],
        )
        .unwrap();

        let first = db.tool("cache_get", json!({"project":"demo"})).unwrap();
        assert_eq!(first["entries"][0]["key"], "pin");
        assert_eq!(first["entries"][1]["key"], "noise.3992");
        assert_eq!(first["entries"].as_array().unwrap().len(), 2);
        assert_eq!(first["truncated"], true);
        assert!(serde_json::to_vec(&first).unwrap().len() <= CACHE_PAGE_BYTES);
        assert_eq!(
            db.render_l0_context("demo", 100)
                .unwrap()
                .lines()
                .next()
                .unwrap(),
            "global / pin (1970-01-01): Pinned [s:1-1]"
        );
        let touched: i64 = c.query_row("SELECT count(*) FROM hot_cache WHERE last_accessed_at > 1 AND source='consolidator'", [], |r|r.get(0)).unwrap();
        assert_eq!(touched, 1);

        let next = db
            .tool(
                "cache_get",
                json!({"project":"demo","cursor":first["next_cursor"]}),
            )
            .unwrap();
        assert_eq!(next["entries"][0]["key"], "noise.3991");
        let skip = db.tool("cache_get", json!({"key":"noise.3989"})).unwrap();
        assert_eq!(
            skip,
            json!({"entries":[],"truncated":true,"next_cursor":null,"skipped_oversized":1})
        );
        let skip_then_resume = db
            .tool(
                "cache_get",
                json!({"prefix":"noise.","limit":1,"cursor":"0:0:3990"}),
            )
            .unwrap();
        assert_eq!(skip_then_resume["next_cursor"], "0:0:3989");
        let resumed = db
            .tool(
                "cache_get",
                json!({"prefix":"noise.","cursor":skip_then_resume["next_cursor"]}),
            )
            .unwrap();
        assert_eq!(resumed["entries"][0]["key"], "noise.3988");
        assert_eq!(resumed["entries"].as_array().unwrap().len(), 10);
        let max = db
            .tool(
                "cache_get",
                json!({"prefix":"noise.","cursor":"0:0:3989","limit":100000}),
            )
            .unwrap();
        assert_eq!(max["entries"].as_array().unwrap().len(), 50);
        assert!(serde_json::to_vec(&max).unwrap().len() <= CACHE_PAGE_BYTES);
        assert_eq!(
            db.tool("cache_get", json!({"prefix":"noise%"})).unwrap()["entries"],
            json!([])
        );
        assert!(db.tool("cache_get", json!({"cursor":"bogus"})).is_err());
        assert!(db.tool("cache_get", json!({"cursor":"0:3990"})).is_err());
    }
    #[test]
    fn cited_cache_history_and_ttl() {
        let (_dir, db) = database();
        db.ingest(batch(json!([event("a", 2)]))).unwrap();
        let mut args = json!({"scope":"project:demo","key":"build","value":"cargo","refs":[{"session_id":"s","from_seq":1,"to_seq":2}]});
        assert!(db.tool("cache_set", args.clone()).is_err());
        args["refs"][0]["to_seq"] = json!(1);
        db.tool("cache_set", args.clone()).unwrap();
        assert!(db.render_l0_context("demo", 200).unwrap().contains("s:1-1"));
        assert!(db.render_l0_context("other", 200).unwrap().is_empty());
        assert!(db.render_l0_context("demo", 2).unwrap().chars().count() <= 2);
        let active = db
            .tool("cache_get", json!({"scope":"project:demo"}))
            .unwrap();
        assert_eq!(active["entries"][0]["access_count"], 2);
        args["value"] = json!("cargo build");
        db.tool("cache_set", args.clone()).unwrap();
        assert_eq!(
            db.tool(
                "cache_invalidate",
                json!({"scope":"project:demo","key":"build","event_id":1,"reason":"superseded"})
            )
            .unwrap()["invalidated"],
            1
        );
        assert_eq!(
            db.tool(
                "sessions_query",
                json!({"sql":"select invalidated_by_event_id from hot_cache order by id"})
            )
            .unwrap()["rows"],
            json!([[null], [1]])
        );
        args["ttl_seconds"] = json!(0);
        db.tool("cache_set", args).unwrap();
        assert!(db.render_l0_context("demo", 200).unwrap().is_empty());
    }
    #[test]
    fn evidence_at_orders_newer_facts_first_and_migration_v1_to_v2() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v1.db");
        {
            let c = Connection::open(&path).unwrap();
            let full = include_str!("schema.sql");
            let before_view = full.split("CREATE VIEW active_hot_cache").next().unwrap();
            let after_idx = full
                .split("WHERE invalidated_at IS NULL;\n")
                .last()
                .unwrap();
            let v1_schema = format!(
                "{}{}",
                before_view.replace("    evidence_at INTEGER NOT NULL DEFAULT 0,\n", ""),
                after_idx
            );
            c.execute_batch(&v1_schema).unwrap();
            c.execute_batch(
                "INSERT INTO sessions(session_id,host,agent,project,started_at,last_event_at,updated_at)
                 VALUES('s1','h','pi','demo',1000,2000,2000);
                 INSERT INTO events(session_id,seq,ts_ms,event_type,content)
                 VALUES('s1',1,1700000000000,'user_message','old'),
                       ('s1',2,1750000000000,'user_message','new');
                 INSERT INTO hot_cache(scope,key,value,refs_json,last_accessed_at,created_at,updated_at,invalidated_at,source)
                 VALUES('project:demo','dead','Old dead','[{\"session_id\":\"s1\",\"from_seq\":1,\"to_seq\":1}]',10,1760000000000,1790000000000,1790000000000,'consolidator'),
                       ('project:demo','newer','Newer fact','[{\"session_id\":\"s1\",\"from_seq\":2,\"to_seq\":2}]',10,1780000000000,1780000000000,NULL,'consolidator'),
                       ('project:demo','older','Older fact','[{\"session_id\":\"s1\",\"from_seq\":1,\"to_seq\":1}]',10,1785000000000,1785000000000,NULL,'consolidator');",
            )
            .unwrap();
            c.pragma_update(None, "user_version", 1).unwrap();
        }
        let db = Db::open(&path).unwrap();
        // Migration backfilled evidence_at and repaired updated_at on dead rows.
        let rows = db
            .tool(
                "sessions_query",
                json!({"sql":"SELECT key, evidence_at, updated_at, invalidated_at FROM hot_cache ORDER BY id"}),
            )
            .unwrap();
        assert_eq!(
            rows["rows"],
            json!([
                [
                    "dead",
                    1700000000000_i64,
                    1760000000000_i64,
                    1790000000000_i64
                ],
                ["newer", 1750000000000_i64, 1780000000000_i64, null],
                ["older", 1700000000000_i64, 1785000000000_i64, null]
            ])
        );
        // active_hot_cache view excludes invalidated rows.
        let active_view = db
            .tool(
                "sessions_query",
                json!({"sql":"SELECT key FROM active_hot_cache ORDER BY evidence_at DESC"}),
            )
            .unwrap();
        assert_eq!(active_view["rows"], json!([["newer"], ["older"]]));
        // cache_get & render_l0_context rank by evidence_at DESC even though 'older' has higher id.
        let page = db.tool("cache_get", json!({"project":"demo"})).unwrap();
        assert_eq!(page["entries"][0]["key"], "newer");
        assert_eq!(page["entries"][0]["evidence_at"], 1750000000000_i64);
        assert_eq!(page["entries"][1]["key"], "older");
        assert_eq!(page["entries"][1]["evidence_at"], 1700000000000_i64);
        let l0 = db.render_l0_context("demo", 500).unwrap();
        let lines: Vec<_> = l0.lines().collect();
        assert!(lines[0].contains("newer (2025-06-15)"));
        assert!(lines[1].contains("older (2023-11-14)"));
        // Invalidating must not bump updated_at.
        db.tool(
            "cache_invalidate",
            json!({"scope":"project:demo","key":"older","reason":"stale"}),
        )
        .unwrap();
        let after_inv = db
            .tool(
                "sessions_query",
                json!({"sql":"SELECT updated_at, invalidated_at IS NOT NULL FROM hot_cache WHERE key='older'"}),
            )
            .unwrap();
        assert_eq!(after_inv["rows"], json!([[1785000000000_i64, 1]]));
    }
}
