use serde_json::{json, Value};
use std::{fs, process::Command};

#[test]
fn codex_catchup_resumes_across_moves_and_replays_without_duplicates() {
    let home = tempfile::tempdir().unwrap();
    let codex = home.path().join("custom-codex");
    let active = codex.join("sessions/2026/01/02");
    let archived = codex.join("archived_sessions");
    fs::create_dir_all(&active).unwrap();
    fs::create_dir_all(&archived).unwrap();
    let file = "rollout-2026-01-02T11-12-13-id.jsonl";
    let transcript = format!(
        "{}\n{}\n",
        json!({"type":"session_meta","timestamp":1767352333,"payload":{"id":"id","cwd":"/work/example"}}),
        json!({"type":"event_msg","timestamp":1767352334,"payload":{"type":"user_message","message":"test"}})
    );
    fs::write(active.join(file), transcript).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bm"))
            .env_clear()
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("CODEX_HOME", &codex)
            .args(["backfill", "--source", "codex"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["records"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(run(&["--dry-run"]), 2);
    assert!(!home.path().join("data").exists());
    assert_eq!(run(&["--limit", "1"]), 1);
    assert_eq!(run(&[]), 1);
    assert_eq!(run(&[]), 0);
    fs::rename(active.join(file), archived.join(file)).unwrap();
    assert_eq!(run(&[]), 2);
    assert_eq!(run(&["--replay-id", "repair"]), 2);
    assert_eq!(run(&["--replay-id", "repair"]), 0);
    let db = rusqlite::Connection::open_with_flags(
        home.path().join("data/bitter-memory/memory.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let totals: (i64, i64) = db
        .query_row(
            "SELECT count(*),min(ts_ms) FROM events WHERE session_id='id'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(totals, (2, 1767352333000));
}

#[test]
fn operational_commands_on_an_existing_log() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("memory.db");
    let run = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_bm"))
            .env_clear()
            .env("HOME", tmp.path())
            .env("BM_DB_PATH", &db)
            .env("BM_HOST", "old")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let path = tmp.path().join(".jcode/sessions");
    fs::create_dir_all(&path).unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    fs::write(path.join("a.json"),json!({"id":"a","created_at":ts,"working_dir":"/tmp/app","messages":[
      {"id":"reply","timestamp":ts,"role":"assistant","content":"release verified","token_usage":{"input_tokens":100,"output_tokens":20,"cost_usd":0.25}}
    ]}).to_string()).unwrap();
    assert_eq!(run(&["backfill", "--source", "jcode"])["records"], 1);
    let name = db.to_str().unwrap();
    assert_eq!(
        run(&["alias-host", "--db", name, "--from", "old", "--to", "new"])["sessions_updated"],
        1
    );
    assert_eq!(run(&["coverage"])["rows"][0][0], "new");
    for _ in 0..2 {
        assert_eq!(run(&["reindex", "--db", name])["dimensions_index"], 1);
        let usage = run(&["usage"]);
        assert_eq!(usage["historical_index_complete"], true);
        assert_eq!(usage["rows"][0][3], 100);
        assert_eq!(usage["rows"][0][9], 0.25);
    }
    assert_eq!(run(&["status"])["local_pending_files"], 0);
    assert_eq!(
        run(&["resume", "app"])["sessions"][0]["recent_evidence"][0]["seq"],
        1
    );
    assert_eq!(
        run(&["search", "How was the release verified?"])[0]["session_id"],
        "a"
    );
}

fn import(home: &std::path::Path, source: &str) -> rusqlite::Connection {
    let out = Command::new(env!("CARGO_BIN_EXE_bm"))
        .env_clear()
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .args(["backfill", "--source", source])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    rusqlite::Connection::open(home.join("data/bitter-memory/memory.db")).unwrap()
}

fn sessions(db: &rusqlite::Connection) -> Vec<(String, i64, Option<String>, String)> {
    db.prepare(
        "SELECT session_id,event_count,json_extract(metadata_json,'$.parent_session_id'),project
         FROM sessions ORDER BY session_id",
    )
    .unwrap()
    .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
    .unwrap()
    .collect::<Result<_, _>>()
    .unwrap()
}

#[test]
fn claude_subagents_import_as_linked_sessions() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join(".claude/projects/demo");
    let subagents = project.join("main/subagents");
    fs::create_dir_all(&subagents).unwrap();
    let line = |side: bool, text: &str| {
        let mut v = json!({"type":"user","sessionId":"main","cwd":"/work/demo","isSidechain":side,
            "timestamp":"2026-01-02T00:00:00Z","message":{"role":"user","content":text}});
        if side {
            v["agentId"] = json!("a1");
        }
        format!("{v}\n")
    };
    fs::write(project.join("main.jsonl"), line(false, "parent prompt")).unwrap();
    fs::write(
        subagents.join("agent-a1.jsonl"),
        line(true, "task") + &line(true, "more"),
    )
    .unwrap();
    assert_eq!(
        sessions(&import(home.path(), "claude")),
        [
            ("main".into(), 1, None, "demo".into()),
            (
                "main:agent-a1".into(),
                2,
                Some("main".into()),
                "demo".into()
            ),
        ]
    );
}

#[test]
fn forked_codex_rollout_keeps_its_own_identity() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".codex/sessions/2026/01/02");
    fs::create_dir_all(&dir).unwrap();
    let lines = [
        json!({"type":"session_meta","payload":{"id":"child","session_id":"parent","cwd":"/work/child",
            "parent_thread_id":"parent","thread_source":"subagent"}}),
        json!({"type":"session_meta","payload":{"id":"parent","cwd":"/work/parent"}}),
        json!({"type":"event_msg","payload":{"type":"agent_message","message":"done"}}),
    ];
    let text: String = lines.iter().map(|v| format!("{v}\n")).collect();
    fs::write(dir.join("rollout-2026-01-02T00-00-00-child.jsonl"), text).unwrap();
    assert_eq!(
        sessions(&import(home.path(), "codex")),
        [("child".into(), 3, Some("parent".into()), "child".into())]
    );
}
