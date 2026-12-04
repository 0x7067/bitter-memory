mod backfill;
mod client;
mod config;
mod consolidator;
mod db;
mod hooks;
mod mcp;
mod models;
mod server;
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use client::{kick, spool_append, Client};
use config::Config;
use models::*;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::SocketAddr,
    path::PathBuf,
};
#[derive(Parser)]
#[command(
    name = "bm",
    version,
    about = "Fleet-wide evidence-backed agent memory"
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}
#[derive(Subcommand)]
enum Cmd {
    Serve {
        #[arg(long, default_value = "127.0.0.1:8420")]
        bind: SocketAddr,
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        token: Option<String>,
    },
    Mcp,
    Hook {
        #[arg(value_parser=["claude","codex","antigravity","grok","cursor","devin"])]
        agent: String,
        #[arg(value_parser=["session-start","user-prompt","stop","post-tool"])]
        event: String,
    },
    Ingest {
        #[arg(long)]
        session: String,
        #[arg(long)]
        agent: String,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value = "system_note")]
        event_type: String,
        #[arg(long, default_value = "")]
        role: String,
        #[arg(long, default_value = "")]
        tool_name: String,
        #[arg(long)]
        content: Option<String>,
        #[arg(long)]
        dedupe_key: Option<String>,
        #[arg(long)]
        transcript_record: bool,
    },
    Flush {
        #[arg(long, hide = true)]
        background: bool,
        #[arg(long, hide = true)]
        refresh_l0: Option<String>,
    },
    Backfill {
        #[arg(long,default_value="all",value_parser=["all","claude","codex","pi","opencode","antigravity"])]
        source: String,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        limit: Option<usize>,
    },
    Consolidate {
        #[arg(long)]
        session: Option<String>,
        #[arg(long, default_value_t = 8)]
        limit: usize,
    },
    Status,
    Query {
        sql: String,
        #[arg(long)]
        limit: Option<usize>,
    },
    Search {
        query: String,
        #[arg(long)]
        layer: Option<String>,
    },
    L0 {
        #[arg(long, default_value = "")]
        project: String,
    },
    Init,
    /// Invoke a memory tool with a JSON arguments object on stdin.
    Tool {
        name: String,
    },
    /// Print MCP tool definitions for native plugin adapters.
    Tools,
}
fn stdin() -> Result<String> {
    let mut v = String::new();
    std::io::stdin().read_to_string(&mut v)?;
    Ok(v)
}
#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    let cli = Cli::parse();
    let mut cfg = Config::load()?;
    let client = Client::new(cfg.clone())?;
    let value = match cli.command {
        Cmd::Serve { bind, db, token } => {
            if let Some(db) = db {
                cfg.db_path = db
            }
            if let Some(token) = token {
                cfg.token = token
            }
            return server::serve(cfg, bind).await;
        }
        Cmd::Mcp => return mcp::run(&client).await,
        Cmd::Hook { agent, event } => {
            let v = serde_json::from_str(&stdin()?).context("invalid hook JSON")?;
            if let Some(out) = hooks::run(&client, &agent, &event, v).await? {
                println!("{out}")
            }
            return Ok(());
        }
        Cmd::Ingest {
            session,
            agent,
            cwd,
            project,
            event_type,
            role,
            tool_name,
            content,
            dedupe_key,
            transcript_record,
        } => {
            let cwd = cwd.unwrap_or_else(|| {
                std::env::current_dir()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
            let mut s = SessionUpsert {
                session_id: session.clone(),
                agent,
                host: cfg.host.clone(),
                project: project.unwrap_or_else(|| backfill::project(&cwd)),
                cwd,
                ..Default::default()
            };
            let data = match content {
                Some(v) => v,
                None => stdin()?,
            };
            anyhow::ensure!(!session.is_empty(), "missing session");
            let events = if transcript_record {
                let v = serde_json::from_str(&data)?;
                backfill::parse_record(
                    &mut s,
                    &v,
                    &dedupe_key.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                )
            } else {
                anyhow::ensure!(
                    EVENT_TYPES.contains(&event_type.as_str()),
                    "unknown event type"
                );
                vec![EventInput {
                    session_id: session,
                    event_type,
                    role,
                    tool_name,
                    content: data,
                    metadata: Value::Null,
                    seq: None,
                    dedupe_key,
                    ts_ms: Some(now()),
                }]
            };
            spool_append(
                &cfg,
                Batch {
                    sessions: vec![s],
                    events,
                },
            )?;
            kick()?;
            json!({"spooled":true})
        }
        Cmd::Flush {
            background,
            refresh_l0,
        } => {
            if let Some(project) = refresh_l0 {
                let _ = tokio::time::timeout(cfg.timeout(), client.l0(&project)).await;
            }
            json!({"flushed":client.flush(background).await?})
        }
        Cmd::Backfill {
            source,
            dry_run,
            limit,
        } => backfill::run(&client, &source, limit.unwrap_or(usize::MAX), dry_run).await?,
        Cmd::Consolidate { session, limit } => client.consolidate(session, limit).await?,
        Cmd::Status => client.stats().await?,
        Cmd::Query { sql, limit } => {
            client
                .tool("sessions_query", json!({"sql":sql,"limit":limit}))
                .await?
        }
        Cmd::Search { query, layer } => {
            client
                .tool("sessions_search", json!({"query":query,"layer":layer}))
                .await?
        }
        Cmd::L0 { project } => {
            print!("{}", client.cached_l0(&project).await);
            return Ok(());
        }
        Cmd::Init => {
            let p = Config::path()?;
            std::fs::create_dir_all(p.parent().unwrap())?;
            let mut f = tempfile::NamedTempFile::new_in(p.parent().unwrap())?;
            f.write_all(toml::to_string_pretty(&Config::default())?.as_bytes())?;
            f.as_file().sync_all()?;
            f.persist_noclobber(&p)
                .context("creating config (existing configs are preserved)")?;
            json!({"config":p})
        }
        Cmd::Tool { name } => client.tool(&name, serde_json::from_str(&stdin()?)?).await?,
        Cmd::Tools => json!(models::tools()),
    };
    println!("{}", serde_json::to_string(&value)?);
    Ok(())
}
