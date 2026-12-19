//! Redact secret-shaped values from stored L2 payloads.
//!
//! The central server is the single choke point for every host, harness and
//! importer. Redaction runs before an event is written, so values never enter
//! the durable transcript or its full-text index.
use crate::db::Db;
use anyhow::Result;
use rusqlite::params;
use serde_json::{json, Value};
use std::{borrow::Cow, collections::BTreeMap, sync::LazyLock};

struct Rule {
    label: &'static str,
    regex: regex::Regex,
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    let patterns: &[(&str, &str)] = &[
        (
            "private-key",
            r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
        ),
        ("anthropic-key", r"sk-ant-[A-Za-z0-9_-]{20,}"),
        (
            "openai-key",
            r"\bsk-(?:proj-|svcacct-|admin-)?[A-Za-z0-9_-]{24,}\b",
        ),
        (
            "github-token",
            r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{20,}\b",
        ),
        ("github-token", r"\bgithub_pat_[A-Za-z0-9_]{20,}\b"),
        ("aws-access-key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
        ("slack-token", r"\bxox[baprs]-[A-Za-z0-9-]{10,}\b"),
        ("google-api-key", r"\bAIza[0-9A-Za-z_-]{30,}\b"),
        (
            "stripe-key",
            r"\b(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}\b",
        ),
        (
            "jwt",
            r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
        ),
        ("bitter-memory-token", r"\bbm_[0-9a-f]{32,}\b"),
    ];
    patterns
        .iter()
        .map(|(label, pattern)| Rule {
            label,
            regex: regex::Regex::new(pattern).expect("valid redaction pattern"),
        })
        .collect()
});

/// Replace secret-shaped values with `[REDACTED:<rule>]`.
pub fn redact(input: &str) -> Cow<'_, str> {
    if !RULES.iter().any(|rule| rule.regex.is_match(input)) {
        return Cow::Borrowed(input);
    }
    let mut output = input.to_string();
    for rule in RULES.iter() {
        if rule.regex.is_match(&output) {
            output = rule
                .regex
                .replace_all(&output, format!("[REDACTED:{}]", rule.label))
                .into_owned();
        }
    }
    Cow::Owned(output)
}

fn hit_labels(text: &str) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for rule in RULES.iter() {
        let n = rule.regex.find_iter(text).count();
        if n > 0 {
            *counts.entry(rule.label).or_insert(0) += n;
        }
    }
    counts
}

/// Rewrite stored payloads. Without `apply` this only reports what would change.
pub fn existing(db: &Db, apply: bool) -> Result<Value> {
    let mut c = db.conn()?;
    let mut scanned = 0i64;
    let mut changed = 0i64;
    let mut hits: BTreeMap<&'static str, i64> = BTreeMap::new();
    let mut last = 0i64;
    loop {
        let batch: Vec<(i64, String, String)> = {
            let mut st = c.prepare_cached(
                "SELECT id,content,metadata_json FROM events WHERE id>? ORDER BY id LIMIT 1000",
            )?;
            let rows = st.query_map([last], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            let rows = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            if rows.is_empty() {
                break;
            }
            last = rows.last().unwrap().0;
            rows
        };
        let mut updates = Vec::new();
        for (id, content, metadata) in batch {
            scanned += 1;
            for (label, n) in hit_labels(&content) {
                *hits.entry(label).or_insert(0) += n as i64;
            }
            for (label, n) in hit_labels(&metadata) {
                *hits.entry(label).or_insert(0) += n as i64;
            }
            let new_content = redact(&content);
            let new_metadata = redact(&metadata);
            if matches!(new_content, Cow::Owned(_)) || matches!(new_metadata, Cow::Owned(_)) {
                changed += 1;
                if apply {
                    updates.push((id, new_content.into_owned(), new_metadata.into_owned()));
                }
            }
        }
        if apply && !updates.is_empty() {
            let tx = c.transaction()?;
            {
                let mut st = tx
                    .prepare_cached("UPDATE events SET content=?2, metadata_json=?3 WHERE id=?1")?;
                for (id, content, metadata) in updates {
                    st.execute(params![id, content, metadata])?;
                }
            }
            tx.commit()?;
        }
    }
    let mut sessions = 0i64;
    let mut last = String::new();
    loop {
        let cursor = last.clone();
        let batch: Vec<(String, String, String, String)> = {
            let mut st = c.prepare_cached(
                "SELECT session_id,title,metadata_json,summary FROM sessions WHERE session_id>? ORDER BY session_id LIMIT 1000",
            )?;
            let rows = st.query_map([cursor.as_str()], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if batch.is_empty() {
            break;
        }
        last = batch.last().unwrap().0.clone();
        let mut updates = Vec::new();
        for (id, title, metadata, summary) in batch {
            let new_title = redact(&title);
            let new_metadata = redact(&metadata);
            let new_summary = redact(&summary);
            if matches!(new_title, Cow::Owned(_))
                || matches!(new_metadata, Cow::Owned(_))
                || matches!(new_summary, Cow::Owned(_))
            {
                sessions += 1;
                if apply {
                    updates.push((
                        id,
                        new_title.into_owned(),
                        new_metadata.into_owned(),
                        new_summary.into_owned(),
                    ));
                }
            }
        }
        if apply && !updates.is_empty() {
            let tx = c.transaction()?;
            {
                let mut st = tx.prepare_cached(
                    "UPDATE sessions SET title=?2, metadata_json=?3, summary=?4 WHERE session_id=?1",
                )?;
                for (id, title, metadata, summary) in updates {
                    st.execute(params![id, title, metadata, summary])?;
                }
            }
            tx.commit()?;
        }
    }
    // Derived L1/L0 text is model-written and may quote secrets from old
    // raw events. Redact all stored text columns, then let the FTS update
    // triggers rebuild their rows.
    let mut derived = 0i64;
    let mut episodes = Vec::new();
    {
        let mut st = c.prepare(
            "SELECT id,topic,summary,entities_json,files_json,decisions_json FROM episodes",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        })?;
        for row in rows {
            let (id, topic, summary, entities, files, decisions) = row?;
            let t = redact(&topic);
            let s = redact(&summary);
            let e = redact(&entities);
            let f = redact(&files);
            let d = redact(&decisions);
            if [&t, &s, &e, &f, &d]
                .iter()
                .any(|v| matches!(v, Cow::Owned(_)))
            {
                derived += 1;
                if apply {
                    episodes.push((
                        id,
                        t.into_owned(),
                        s.into_owned(),
                        e.into_owned(),
                        f.into_owned(),
                        d.into_owned(),
                    ));
                }
            }
        }
    }
    if apply && !episodes.is_empty() {
        let tx = c.transaction()?;
        {
            let mut st = tx.prepare_cached(
                "UPDATE episodes SET topic=?2,summary=?3,entities_json=?4,files_json=?5,decisions_json=?6 WHERE id=?1",
            )?;
            for (id, topic, summary, entities, files, decisions) in episodes {
                st.execute(params![id, topic, summary, entities, files, decisions])?;
            }
        }
        tx.commit()?;
    }
    let mut cache = Vec::new();
    {
        let mut st = c.prepare("SELECT id,key,value FROM hot_cache")?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, key, value) = row?;
            let new_value = redact(&value);
            if matches!(new_value, Cow::Owned(_)) {
                derived += 1;
                // Keep keys stable so active-fact lookups do not silently change.
                let _ = key;
                if apply {
                    cache.push((id, new_value.into_owned()));
                }
            }
        }
    }
    if apply && !cache.is_empty() {
        let tx = c.transaction()?;
        {
            let mut st = tx.prepare_cached("UPDATE hot_cache SET value=?2 WHERE id=?1")?;
            for (id, value) in cache {
                st.execute(params![id, value])?;
            }
        }
        tx.commit()?;
    }
    Ok(json!({
        "dry_run": !apply,
        "events_scanned": scanned,
        "events_redacted": changed,
        "sessions_redacted": sessions,
        "derived_redacted": derived,
        "matches": hits,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Batch;
    use rusqlite::params;

    #[test]
    fn redacts_common_credentials_and_keeps_ordinary_text() {
        let ghost = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let aws = "AKIAABCDEFGHIJKLMNOP";
        let anthropic = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789";
        let private =
            "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\nBBBB\n-----END OPENSSH PRIVATE KEY-----";
        let input =
            format!("token {ghost} key {aws}\n{anthropic}\n{private}\njust code and sk-learn");
        let out = redact(&input);
        assert!(!out.contains("ghp_"));
        assert!(!out.contains("AKIA"));
        assert!(!out.contains("sk-ant"));
        assert!(!out.contains("AAAA"));
        assert!(out.contains("[REDACTED:github-token]"));
        assert!(out.contains("[REDACTED:aws-access-key]"));
        assert!(out.contains("[REDACTED:anthropic-key]"));
        assert!(out.contains("[REDACTED:private-key]"));
        assert!(out.contains("sk-learn"));
        assert_eq!(redact("plain output"), "plain output");
    }

    #[test]
    fn ingest_and_scrub_remove_secrets_from_storage() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Db::open(&dir.path().join("db"))?;
        let secret = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let batch: Batch = serde_json::from_value(json!({
            "sessions":[{"session_id":"s","host":"h","agent":"claude","title":format!("pasted {secret}")}],
            "events":[{
                "session_id":"s","event_type":"tool_result","role":"tool",
                "content":format!("stdout {secret} done"),
                "metadata":{"token":secret,"nested":{"list":[secret,"safe"]}}
            }]
        }))?;
        db.ingest(batch)?;
        let c = db.conn()?;
        let (content, meta): (String, String) = c.query_row(
            "SELECT content,metadata_json FROM events WHERE session_id='s'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert!(!content.contains(secret) && content.contains("[REDACTED:github-token]"));
        assert!(!meta.contains(secret) && meta.contains("[REDACTED:github-token]"));
        let title: String =
            c.query_row("SELECT title FROM sessions WHERE session_id='s'", [], |r| {
                r.get(0)
            })?;
        assert!(!title.contains(secret));

        // Legacy rows written before ingest redaction are reported, then removed.
        // Simulate a legacy row by inserting with the server's policy disabled.
        db.conn()?.execute(
            "INSERT INTO events(session_id,seq,dedupe_key,ts_ms,event_type,role,tool_name,content,metadata_json) VALUES('s',2,'legacy:1',0,'tool_result','tool','',?1,?2)",
            params![format!("legacy {secret}"), json!({"raw": secret}).to_string()],
        )?;
        c.execute(
            "INSERT INTO episodes(session_id,from_seq,to_seq,topic,summary,created_at) VALUES('s',99,99,'t',?1,0)",
            params![format!("summary {secret}")],
        )?;
        c.execute(
            "INSERT INTO hot_cache(scope,key,value,refs_json,last_accessed_at,created_at,updated_at) VALUES('global','fact',?1,'[]',0,0,0)",
            params![format!("fact {secret}")],
        )?;
        let dry = existing(&db, false)?;
        assert_eq!(dry["events_redacted"], 1);
        assert_eq!(dry["derived_redacted"], 2);
        assert_eq!(dry["dry_run"], true);
        let before: i64 = c.query_row(
            "SELECT count(*) FROM events WHERE content LIKE '%ghp_%'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(before, 1);
        let applied = existing(&db, true)?;
        assert_eq!(applied["events_redacted"], 1);
        assert_eq!(applied["derived_redacted"], 2);
        let after: i64 = c.query_row("SELECT count(*) FROM events WHERE content LIKE '%ghp_%' OR metadata_json LIKE '%ghp_%'", [], |r| r.get(0))?;
        assert_eq!(after, 0);
        let derived_left: i64 = c.query_row(
            "SELECT (SELECT count(*) FROM episodes WHERE summary LIKE '%ghp_%') + (SELECT count(*) FROM hot_cache WHERE value LIKE '%ghp_%')",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(derived_left, 0);
        Ok(())
    }
}
