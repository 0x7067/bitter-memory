use crate::{
    backfill::{field, project, tail},
    client::{digest, kick, spool_append, Client},
    models::*,
};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::path::Path;
pub async fn run(client: &Client, agent: &str, event: &str, v: Value) -> Result<Option<Value>> {
    let c = &client.config;
    let cwd = field(&v, &["cwd", "workspace_root", "project_dir"]);
    let cwd = if cwd.is_empty() {
        v["workspace_roots"][0].as_str().unwrap_or("")
    } else {
        cwd
    };
    let mut project_name = field(&v, &["project"]).to_string();
    if project_name.is_empty() {
        project_name = project(cwd)
    }
    let transcript = field(&v, &["transcript_path", "transcriptPath"]);
    let mut id = field(
        &v,
        &[
            "session_id",
            "sessionId",
            "conversation_id",
            "conversationId",
            "thread_id",
            "thread-id",
        ],
    )
    .to_owned();
    if id.is_empty() {
        id = Path::new(transcript)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
    let session = SessionUpsert {
        session_id: id.clone(),
        agent: agent.into(),
        host: c.host.clone(),
        cwd: cwd.into(),
        project: project_name.clone(),
        branch: field(&v, &["branch", "gitBranch"]).into(),
        ..Default::default()
    };
    let key = v
        .get("event_id")
        .and_then(Value::as_str)
        .map(|s| digest(format!("{agent}:{id}:{event}:{s}")));
    if event == "session-start" {
        if !id.is_empty() {
            spool_append(
                c,
                Batch {
                    sessions: vec![session],
                    events: vec![],
                },
            )?;
        }
        let (_, context) = tokio::join!(
            tokio::time::timeout(c.timeout(), client.spool_flush()),
            client.cached_l0(&project_name)
        );
        return Ok(Some(
            json!({"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":format!("<bitter-memory-l0>\n{context}</bitter-memory-l0>")}}),
        ));
    }
    anyhow::ensure!(
        !id.is_empty(),
        "hook requires session_id or transcript_path"
    );
    let mut events = vec![];
    let mut push = |kind: &str, role: &str, data: &Value| {
        events.push(EventInput {
            session_id: id.clone(),
            event_type: kind.into(),
            role: role.into(),
            content: data
                .as_str()
                .map(String::from)
                .unwrap_or_else(|| data.to_string()),
            tool_name: field(&v, &["tool_name", "toolName"]).into(),
            metadata: v.clone(),
            ts_ms: Some(now()),
            seq: None,
            dedupe_key: key.as_ref().map(|s| format!("{s}:{kind}")),
        })
    };
    match event {
        "user-prompt" => push(
            "user_message",
            "user",
            v.get("prompt")
                .or(v.get("user_prompt"))
                .or(v.get("message"))
                .unwrap_or(&v),
        ),
        "post-tool" => {
            if let Some(input) = v.get("tool_input").or(v.get("input")) {
                push("tool_call", "assistant", input)
            }
            push(
                "tool_result",
                "tool",
                v.get("tool_response")
                    .or(v.get("tool_result"))
                    .or(v.get("result"))
                    .unwrap_or(&v),
            )
        }
        "stop" => {
            if !transcript.is_empty() {
                if let Err(err) = tail(
                    c,
                    agent,
                    Path::new(transcript),
                    Some(&session),
                    &c.state("hook-cursors.json"),
                    usize::MAX,
                    false,
                ) {
                    tracing::warn!(%err,"transcript tail failed")
                }
            }
            if transcript.is_empty() {
                if let Some(text) = v
                    .get("last_assistant_message")
                    .or(v.get("last-assistant-message"))
                {
                    push("assistant_message", "assistant", text)
                }
            }
            push("outcome", "system", &v)
        }
        _ => anyhow::bail!("unknown hook event"),
    }
    spool_append(
        c,
        Batch {
            sessions: vec![session],
            events,
        },
    )?;
    kick().context("launching spool flush")?;
    Ok(None)
}
