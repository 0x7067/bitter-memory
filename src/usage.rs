//! Sparse, rebuildable projection. Never sum cumulative token snapshots.
use crate::db::Db;
use anyhow::Result;
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::Value;

pub fn init(c: &Connection) -> Result<()> {
    if c.table_exists(None, "usage_progress")?
        && c.query_row(
            "SELECT EXISTS(SELECT 1 FROM usage_progress WHERE singleton=1)",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Ok(());
    }
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS event_usage (
            event_id INTEGER PRIMARY KEY REFERENCES events(id) ON DELETE CASCADE,
            session_id TEXT NOT NULL,
            ts_ms INTEGER NOT NULL,
            model TEXT,
            input_tokens INTEGER, output_tokens INTEGER,
            cache_read_tokens INTEGER, cache_write_tokens INTEGER,
            reasoning_tokens INTEGER, total_tokens INTEGER, cost_usd REAL,
            source_key TEXT,
            UNIQUE(session_id,source_key)
        );
        CREATE INDEX IF NOT EXISTS usage_time ON event_usage(ts_ms);
        CREATE TABLE IF NOT EXISTS usage_progress (
            singleton INTEGER PRIMARY KEY CHECK(singleton=1),
            through_id INTEGER NOT NULL, target_id INTEGER NOT NULL
        );
        INSERT OR IGNORE INTO usage_progress VALUES(1,0,(SELECT coalesce(max(id),0) FROM events));",
    )?;
    Ok(())
}

fn count(v: &Value, names: &[&str]) -> Option<i64> {
    names.iter().find_map(|k| v[k].as_i64().filter(|n| *n >= 0))
}

// Mutable sources may finish accounting after the text was saved. Preserve
// each revision in L2, but charge a logical message once in event_usage.
// Only the first part carries the original metadata.
pub fn snapshot_usage(events: &mut [crate::models::EventInput], source: &str, message: &str) {
    let Some(first) = events.first_mut() else {
        return;
    };
    let v = &mut first.metadata;
    if !v["usage"].is_object() && !v["token_usage"].is_object() {
        return;
    }
    if let Some(key) = &mut first.dedupe_key {
        *key = crate::client::digest(
            serde_json::json!([key, v["usage"], v["token_usage"], v["cost"], v["cost_usd"]])
                .to_string(),
        );
    }
    v["bm_usage_key"] = Value::String(format!("{source}:{message}"));
}

pub fn record(c: &Connection, id: i64, session: &str, ts: i64, v: &Value) -> Result<()> {
    if v["bm_opencode_kind"] == "part" {
        return Ok(());
    }
    let (msg, u, key) = if let Some(info) = v
        .pointer("/payload/info")
        .filter(|_| v["payload"]["type"] == "token_count")
    {
        let key =
            count(&info["total_token_usage"], &["total_tokens"]).map(|n| format!("codex:{n}"));
        (&v["payload"], &info["last_token_usage"], key)
    } else if let Some(u) = v.pointer("/message/usage") {
        let msg = &v["message"];
        let key = msg["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| format!("message:{s}"));
        (msg, u, key)
    } else if let Some(u) = v
        .get("usage")
        .filter(|u| u.is_object())
        .or_else(|| v.get("token_usage"))
    {
        (v, u, v["bm_usage_key"].as_str().map(str::to_owned))
    } else if v["tokens"].is_object() && v["type"] != "step-finish" {
        (
            v,
            &v["tokens"],
            v["bm_usage_key"].as_str().map(str::to_owned),
        )
    } else {
        return Ok(());
    };
    let input = count(
        u,
        &[
            "input_tokens",
            "prompt_tokens",
            "inputTokens",
            "promptTokens",
            "input",
        ],
    );
    let output = count(
        u,
        &[
            "output_tokens",
            "completion_tokens",
            "outputTokens",
            "completionTokens",
            "output",
        ],
    );
    let read = count(
        u,
        &[
            "cache_read_input_tokens",
            "cached_input_tokens",
            "cacheRead",
        ],
    )
    .or_else(|| count(&u["cache"], &["read"]))
    .or_else(|| count(&u["prompt_tokens_details"], &["cached_tokens"]));
    let write = count(
        u,
        &[
            "cache_creation_input_tokens",
            "cache_write_input_tokens",
            "cacheWrite",
        ],
    )
    .or_else(|| count(&u["cache"], &["write"]));
    let reasoning = count(u, &["reasoning_output_tokens", "reasoning"])
        .or_else(|| count(&u["completion_tokens_details"], &["reasoning_tokens"]));
    let total = count(u, &["total_tokens", "totalTokens", "total"]);
    let cost = [
        &u["cost"]["total"],
        &u["cost"],
        &u["cost_usd"],
        &msg["cost_usd"],
        &msg["cost"],
        &v["cost_usd"],
    ]
    .iter()
    .find_map(|n| n.as_f64().filter(|x| x.is_finite() && *x >= 0.0));
    if cost.is_none()
        && [input, output, read, write, reasoning, total]
            .iter()
            .all(Option::is_none)
    {
        return Ok(());
    }
    let model = msg["model"]
        .as_str()
        .or_else(|| msg["modelID"].as_str())
        .or_else(|| msg["model"]["modelID"].as_str())
        .or_else(|| v["model"].as_str());
    // Claude Code writes locally generated messages with zeroed usage.
    if model == Some("<synthetic>") {
        return Ok(());
    }
    c.prepare_cached(
        "INSERT INTO event_usage(event_id,session_id,ts_ms,model,input_tokens,output_tokens,
         cache_read_tokens,cache_write_tokens,reasoning_tokens,total_tokens,cost_usd,source_key)
         VALUES(?,?,?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(session_id,source_key) DO UPDATE SET
            event_id=excluded.event_id,ts_ms=excluded.ts_ms,model=excluded.model,
            input_tokens=excluded.input_tokens,output_tokens=excluded.output_tokens,
            cache_read_tokens=excluded.cache_read_tokens,cache_write_tokens=excluded.cache_write_tokens,
            reasoning_tokens=excluded.reasoning_tokens,total_tokens=excluded.total_tokens,
            cost_usd=excluded.cost_usd
         WHERE CASE WHEN excluded.source_key GLOB 'codex:*'
            THEN excluded.event_id<event_usage.event_id
            ELSE excluded.event_id>event_usage.event_id END
         ON CONFLICT(event_id) DO NOTHING"
    )?.execute(params![id,session,ts,model,input,output,read,write,reasoning,total,cost,key])?;
    Ok(())
}

// Limit read snapshots and release the writer between batches. Progress and rows
// commit together, so interruption costs at most the current batch.
pub fn backfill(db: &Db) -> Result<()> {
    let reader = db.conn()?;
    let mut writer = db.conn()?;
    reader.execute(
        "UPDATE usage_progress SET target_id=(SELECT coalesce(max(id),0) FROM events)",
        [],
    )?;
    let mut scan = reader.prepare("SELECT id,session_id,ts_ms,metadata_json FROM events WHERE id>? AND id<=? ORDER BY id LIMIT 512")?;
    loop {
        let (start, target): (i64, i64) =
            reader.query_row("SELECT through_id,target_id FROM usage_progress", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        if start >= target {
            return Ok(());
        }
        let mut rows = scan.query([start, target])?;
        let mut bytes = 0;
        let mut end = start;
        let mut batch = Vec::new();
        while let Some(row) = rows.next()? {
            end = row.get(0)?;
            let raw = row.get_ref(3)?.as_str()?;
            bytes += raw.len();
            if raw.contains("usage") || raw.contains("tokens") {
                if let Ok(v) = serde_json::from_str::<Value>(raw) {
                    batch.push((end, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, v));
                }
            }
            if bytes >= 4 * 1024 * 1024 {
                break;
            }
        }
        drop(rows);
        if end == start {
            end = target;
        }
        let tx = writer.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (id, session, ts, v) in batch {
            record(&tx, id, &session, ts, &v)?;
        }
        tx.execute(
            "UPDATE usage_progress SET through_id=max(through_id,?)",
            [end],
        )?;
        tx.commit()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn mutable_usage_preserves_revisions_but_counts_each_message_once() -> Result<()> {
        use crate::models::{Batch, SessionUpsert};
        let dir = tempfile::tempdir()?;
        let db = Db::open(&dir.path().join("memory.db"))?;
        for (source, field) in [("jcode", "token_usage"), ("cursor", "usage")] {
            let mut s = SessionUpsert {
                session_id: source.into(),
                agent: source.into(),
                ..Default::default()
            };
            for (text, usage) in [
                ("hello", None),
                ("hello", Some(2)),
                ("hello", Some(3)),
                ("updated", Some(4)),
                ("updated", Some(4)),
            ] {
                let mut msg = json!({"role":"assistant","content":text});
                if let Some(n) = usage {
                    msg[field] = json!({"output_tokens":n});
                }
                let mut events = crate::backfill::parse_record(&mut s, msg, "mid");
                snapshot_usage(&mut events, source, "mid");
                db.ingest(Batch {
                    sessions: vec![s.clone()],
                    events,
                })?;
            }
        }
        let c = db.conn()?;
        assert_eq!(
            c.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))?,
            8
        );
        assert_eq!(
            c.query_row("SELECT sum(output_tokens) FROM event_usage", [], |r| r
                .get::<_, i64>(0))?,
            8
        );
        Ok(())
    }

    #[test]
    fn usage_is_sparse_idempotent_and_resumable() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(&dir.path().join("memory.db"))?;
        let c = db.conn()?;
        let codex = json!({"payload":{"type":"token_count","info":{
            "last_token_usage":{"input_tokens":9,"cached_input_tokens":4,"output_tokens":2,"total_tokens":11},
            "total_token_usage":{"total_tokens":999}
        }}});
        let items = [
            codex.clone(),
            codex,
            json!({"message":{"id":"m","usage":{"input_tokens":5,"output_tokens":1}}}),
            json!({"message":{"id":"m","usage":{"input_tokens":5,"output_tokens":3}}}),
            json!({"message":{"usage":{"input":3,"cacheRead":8,"cost":{"total":0.125}}}}),
            json!({"token_usage":{"input_tokens":7,"output_tokens":4}}),
            json!({"tokens":{"input":11,"cache":{"write":50}},"cost":0}),
            json!({"message":{"id":"local","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0}}}),
            json!({"usage":{"input":-5}}),
            json!({"payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":999}}}}),
        ];
        let events:Vec<_>=items.iter().map(|v|json!({"session_id":"usage","event_type":"system_note","content":"","metadata":v})).collect();
        db.ingest(serde_json::from_value(json!({"events":events}))?)?;
        let verify = || -> Result<()> {
            let counts = c.query_row("SELECT count(*),sum(input_tokens),sum(output_tokens),sum(cache_read_tokens),sum(cache_write_tokens),sum(total_tokens),count(cost_usd),sum(cost_usd) FROM event_usage", [], |r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,i64>(6)?,r.get::<_,f64>(7)?)))?;
            assert_eq!(counts, (5, 35, 9, 12, 50, 11, 2, 0.125));
            Ok(())
        };
        verify()?;
        assert_eq!(
            c.query_row(
                "SELECT event_id FROM event_usage WHERE source_key='codex:999'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        c.execute("DELETE FROM event_usage WHERE event_id>2", [])?;
        c.execute("UPDATE usage_progress SET through_id=2", [])?;
        backfill(&db)?;
        verify()?;
        backfill(&db)?;
        verify()
    }
}
