use crate::{client::Client, models::tools};
use anyhow::Result;
use serde_json::{json, Value};
use std::io::{BufRead, Write};
fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}
async fn handle(c: &Client, v: Value) -> Option<Value> {
    let id = &v["id"];
    if v["jsonrpc"] != "2.0" || !v["method"].is_string() {
        return Some(error(id, -32600, "Invalid Request"));
    }
    v.get("id")?;
    let result = match v["method"].as_str()? {
        "initialize" => {
            let supported = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
            let version = v
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
                .filter(|s| supported.contains(s))
                .unwrap_or(supported[0]);
            json!({"protocolVersion":version,"serverInfo":{"name":"bitter-memory","version":env!("CARGO_PKG_VERSION")},"capabilities":{"tools":{}},"instructions":"Use the injected L0 context or a targeted cache_get lookup for durable facts. Use sessions_resume for project handoffs. Search sessions or episodes for historical pointers, read verbatim events, and cite L2 sequence ranges when updating memory."})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => {
            let Some(name) = v.pointer("/params/name").and_then(Value::as_str) else {
                return Some(error(id, -32602, "Missing tool name"));
            };
            if !tools().iter().any(|t| t["name"] == name) {
                return Some(error(id, -32602, "Unknown tool"));
            }
            let args = v
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match c.tool(name, args).await {
                Ok(data) => {
                    json!({"content":[{"type":"text","text":data.to_string()}],"isError":false})
                }
                Err(e) => json!({"content":[{"type":"text","text":e.to_string()}],"isError":true}),
            }
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
pub async fn run(c: &Client) -> Result<()> {
    let input = std::io::stdin();
    let mut out = std::io::stdout().lock();
    for line in input.lock().lines() {
        let line = line?;
        let reply = match serde_json::from_str(&line) {
            Ok(v) => handle(c, v).await,
            Err(_) => Some(error(&Value::Null, -32700, "Parse error")),
        };
        if let Some(v) = reply {
            serde_json::to_writer(&mut out, &v)?;
            writeln!(out)?;
            out.flush()?
        }
    }
    Ok(())
}
