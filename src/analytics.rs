//! Narrow access paths for wide transcripts. Large existing logs opt in via reindex.
use crate::{
    db::{objects, Db},
    models::Resume,
};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

const INDEX: &str = "CREATE INDEX IF NOT EXISTS events_dimensions
    ON events(ts_ms,event_type,role,tool_name,session_id,seq)";

pub fn init(c: &Connection) -> Result<()> {
    c.execute_batch(
        "CREATE INDEX IF NOT EXISTS sessions_project_recent
        ON sessions(project,last_event_at DESC,session_id);
        CREATE INDEX IF NOT EXISTS sessions_agent_host ON sessions(agent,host,session_id)",
    )?;
    if !c.query_row("SELECT EXISTS(SELECT 1 FROM events)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        c.execute_batch(INDEX)?;
    }
    Ok(())
}

pub fn reindex(db: &Db) -> Result<Value> {
    db.conn()?.execute_batch(INDEX)?;
    crate::usage::backfill(db)?;
    Db::stats(&db.conn()?)
}

pub fn resume(c: &Connection, p: Resume) -> Result<Value> {
    ensure!(!p.project.trim().is_empty(), "specify a project");
    // Read one snapshot so a concurrent ingest cannot change project attribution mid-call.
    let tx = c.unchecked_transaction()?;
    let mut sessions = objects(
        &tx,
        "SELECT session_id,agent,host,last_event_at,branch,substr(title,1,180) title,
        summary_through_seq,event_count FROM sessions WHERE project=?1 AND event_count>0
        AND (?2 IS NULL OR session_id<>?2)
        ORDER BY last_event_at DESC,session_id LIMIT ?3",
        params![
            p.project,
            p.exclude_session,
            p.limit.unwrap_or(3).clamp(1, 6) as i64
        ],
    )?;
    for s in &mut sessions {
        let id = s["session_id"].as_str().unwrap();
        // Bound the scan even for tool-heavy sessions with no human input.
        let evidence=objects(&tx, "WITH tail AS MATERIALIZED (
            SELECT seq,event_type,ts_ms,substr(content,1,600) excerpt FROM events
            WHERE session_id=?1 ORDER BY seq DESC LIMIT 80
        ), distinct_turns AS (
            SELECT *, lag(ts_ms) OVER (PARTITION BY event_type,excerpt ORDER BY seq DESC) AS newer
            FROM tail
        ), ranked AS (
            SELECT *,row_number() OVER(PARTITION BY event_type ORDER BY seq DESC) AS n
            FROM distinct_turns WHERE (newer IS NULL OR abs(1.0*newer-ts_ms)>=1000) AND event_type IN ('user_message','assistant_message','outcome','error')
            AND trim(excerpt)<>'' AND ltrim(excerpt) NOT LIKE '[bb system]%'
            AND ltrim(excerpt) NOT LIKE '<task-notification%'
        ) SELECT seq,event_type,ts_ms,excerpt FROM ranked WHERE n<=2 ORDER BY seq",[id])?;
        let episodes=objects(&tx,"SELECT from_seq,to_seq,substr(summary,1,600) summary,
            substr(decisions_json,1,500) decisions_excerpt FROM episodes WHERE session_id=? ORDER BY to_seq DESC LIMIT 1",[id])?;
        s["recent_evidence"] = json!(evidence);
        s["latest_episode"] = json!(episodes.first());
    }
    Ok(
        json!({"project":p.project,"sessions":sessions,"guidance":"Historical excerpts only. Verify decisions and later corrections with sessions_read before acting."}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resume_scopes_history_and_points_to_verbatim_evidence() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(&dir.path().join("db"))?;
        db.ingest(serde_json::from_value(json!({
          "sessions":[{"session_id":"a","project":"app","host":"h","agent":"codex"},{"session_id":"b","project":"other","host":"h","agent":"codex"}],
          "events":[{"session_id":"a","event_type":"user_message","content":"fix it"},
          {"session_id":"a","event_type":"user_message","content":"[bb system] ignore"},
          {"session_id":"b","event_type":"outcome","content":"decoy"}]}))?)?;
        let result = db.tool("sessions_resume", json!({"project":"app"}))?;
        assert_eq!(result["sessions"].as_array().unwrap().len(), 1);
        let evidence = &result["sessions"][0]["recent_evidence"];
        assert_eq!(evidence.as_array().unwrap().len(), 1);
        assert_eq!(evidence[0]["seq"], 1);
        assert_eq!(evidence[0]["excerpt"], "fix it");
        let plan=objects(&db.conn()?,"EXPLAIN QUERY PLAN SELECT event_type,count(*) FROM events WHERE ts_ms>0 GROUP BY event_type",[])?;
        assert!(json!(plan)
            .to_string()
            .contains("COVERING INDEX events_dimensions"));
        Ok(())
    }
}
