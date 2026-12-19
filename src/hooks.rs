use crate::{
    backfill::{field, project, tail},
    client::{digest, kick, kick_with_refresh, spool_append, Client},
    models::*,
};
use anyhow::{Context, Result};
use serde_json::{json, Value};
use std::{env, path::Path};

fn is_worker_lane(v: &Value, transcript: &str) -> bool {
    if env::var("BM_SKIP_L0").is_ok_and(|val| val == "1")
        || env::var_os("CLAUDE_CODE_CHILD_SESSION").is_some_and(|val| !val.is_empty())
        || env::var("CLAUDE_CODE_HEADLESS").is_ok_and(|val| val == "1")
    {
        return true;
    }
    if !field(v, &["agent_id", "agentId", "agent_type", "agentType"]).is_empty() {
        return true;
    }
    if v.get("is_sidechain")
        .or_else(|| v.get("isSidechain"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    transcript.contains("/subagents/") || transcript.contains("\\subagents\\")
}
// A missing or blank event ID gives no evidence that repeated prompts are
// duplicates. Let spool_append allocate independent durable replay keys.
fn event_key(v: &Value, agent: &str, id: &str, event: &str) -> Option<String> {
    ["event_id", "eventId", "event-id"]
        .iter()
        .find_map(|field| match v.get(*field)? {
            Value::String(s) if !s.trim().is_empty() => {
                Some(digest(format!("{agent}:{id}:{event}:{s}")))
            }
            Value::Number(n) if n.is_u64() => Some(digest(format!("{agent}:{id}:{event}:{n}"))),
            _ => None,
        })
}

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
    let key = event_key(&v, agent, &id, event);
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
        if is_worker_lane(&v, transcript) {
            let _ = kick();
            return Ok(None);
        }
        let sync_l0 = env::var("BM_SYNC_L0").is_ok_and(|val| val == "1");
        let context = if !sync_l0 {
            if let Some((cached, fresh)) = client.read_cached_l0(&project_name) {
                let _ = kick_with_refresh(if fresh { None } else { Some(&project_name) });
                cached
            } else {
                let _ = kick();
                client.cached_l0(&project_name).await
            }
        } else {
            let (_, context) = tokio::join!(
                tokio::time::timeout(c.timeout(), client.spool_flush()),
                client.cached_l0(&project_name)
            );
            context
        };
        let text = format!("<bitter-memory-l0>\n{context}</bitter-memory-l0>");
        return Ok(Some(if agent == "cursor" {
            // Cursor sessionStart hooks return top-level additional_context.
            json!({"additional_context":text})
        } else {
            json!({"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":text}})
        }));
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
                    .or(v.get("tool_output"))
                    .or(v.get("tool_result"))
                    .or(v.get("result"))
                    .unwrap_or(&v),
            )
        }
        "stop" => {
            let mut needs_fallback = transcript.is_empty();
            if !needs_fallback {
                if let Err(err) = tail(
                    c,
                    agent,
                    Path::new(transcript),
                    Some(&session),
                    &c.state("hook-cursors.json"),
                    usize::MAX,
                    false,
                ) {
                    needs_fallback = true;
                    tracing::warn!(%err,"transcript tail failed")
                }
            }
            if needs_fallback {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_identity_accepts_aliases_without_collapsing_blank_ids() {
        let key = |v| event_key(&v, "claude", "s", "user-prompt");
        assert_eq!(key(json!({"event_id":" "})), None);
        let original = key(json!({"event_id":"42"})).unwrap();
        assert_eq!(original, digest("claude:s:user-prompt:42"));
        assert_eq!(key(json!({"eventId":42})).unwrap(), original);
        assert_eq!(key(json!({"event-id":"42"})).unwrap(), original);
    }
}
