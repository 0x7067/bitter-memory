use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

fn bm(root: &Path, args: &[&str], input: Option<&Value>) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_bm"))
        .args(args)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("BM_DB_PATH", root.join("test.db"))
        .env("BM_SERVER_URL", "")
        .env("BM_L0_CACHE_TTL_SECS", "60")
        .env("BM_SYNC_L0", "0")
        .env("BM_SKIP_L0", "0")
        .env_remove("CLAUDE_CODE_CHILD_SESSION")
        .env_remove("CLAUDE_CODE_HEADLESS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(input) = input {
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.to_string().as_bytes())
            .unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn session_start_omits_expired_entries_without_losing_durable_ones() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    bm(
        root,
        &[
            "ingest",
            "--session",
            "fixture",
            "--agent",
            "claude",
            "--project",
            "fixture",
            "--content",
            "synthetic evidence",
        ],
        None,
    );
    bm(root, &["flush"], None);

    for (key, value, ttl) in [
        ("temporary", "synthetic temporary fact", Some(3600)),
        ("durable", "synthetic durable fact", None),
    ] {
        bm(
            root,
            &["tool", "cache_set"],
            Some(&json!({
                "scope": "project:fixture", "key": key, "value": value,
                "refs": [{"session_id": "fixture", "from_seq": 1, "to_seq": 1}],
                "ttl_seconds": ttl,
            })),
        );
    }
    let initial = bm(root, &["l0", "--project", "fixture"], None);
    assert!(initial.contains("synthetic temporary fact"));
    assert!(initial.contains("synthetic durable fact"));

    let snapshot = fs::read_dir(root.join("cache").join("bitter-memory"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().ends_with(".v3.json"))
        .expect("versioned startup snapshot");
    let mut snapshot_data: Value = serde_json::from_slice(&fs::read(&snapshot).unwrap()).unwrap();
    let temporary = snapshot_data["entries"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|entry| {
            entry["text"]
                .as_str()
                .unwrap()
                .contains("synthetic temporary fact")
        })
        .unwrap();
    assert!(temporary["expires_at"].as_i64().is_some());
    // Simulate advancing the clock past the fact's TTL, without waiting
    // or making the snapshot's file timestamp old.
    temporary["expires_at"] = json!(1);
    fs::write(snapshot, serde_json::to_vec(&snapshot_data).unwrap()).unwrap();

    let result = bm(
        root,
        &["hook", "claude", "session-start"],
        Some(&json!({"project": "fixture"})),
    );
    assert!(!result.contains("synthetic temporary fact"));
    assert!(result.contains("synthetic durable fact"));
}
