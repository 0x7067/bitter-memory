mod analytics;
mod backfill;
mod client;
mod config;
mod consolidator;
mod db;
mod hooks;
mod mcp;
mod models;
mod redact;
mod server;
mod ui;
mod usage;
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
    /// Build the event covering index and resume historical usage extraction.
    Reindex {
        #[arg(long)]
        db: PathBuf,
    },
    /// Persist a canonical host name for existing sessions and future imports.
    AliasHost {
        #[arg(long)]
        db: PathBuf,
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
    },
    /// Redact secret-shaped values in stored payloads; reports unless --apply.
    Redact {
        #[arg(long)]
        db: Option<PathBuf>,
        #[arg(long)]
        apply: bool,
    },
    /// Retrieve recent project evidence, optionally excluding the current session.
    Resume {
        project: String,
        #[arg(long)]
        exclude_session: Option<String>,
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
        #[arg(long,default_value="all",value_parser=["all","claude","codex","pi","opencode","antigravity","jcode","cursor"])]
        source: String,
        /// Use a separate checkpoint set to recover missing data. Reuse the ID to resume.
        #[arg(long)]
        replay_id: Option<String>,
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
    /// Report populated and empty sessions, turns and latest capture per host and agent.
    Coverage,
    /// Aggregate reported usage, including the number of priced reports, over recent days.
    Usage {
        #[arg(long, default_value_t = 7)]
        days: u32,
    },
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
fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    let cli = Cli::parse();
    // Short-lived capture processes can drive their futures on the calling thread.
    let mut runtime = match cli.command {
        Cmd::Hook { .. } | Cmd::Ingest { .. } | Cmd::Flush { .. } => {
            tokio::runtime::Builder::new_current_thread()
        }
        _ => {
            let mut builder = tokio::runtime::Builder::new_multi_thread();
            builder.worker_threads(2);
            builder
        }
    };
    runtime.enable_all().build()?.block_on(run(cli))
}

async fn run(cli: Cli) -> Result<()> {
    let mut cfg = Config::load()?;
    let client = Client::new(cfg.clone());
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
        Cmd::Resume {
            project,
            exclude_session,
        } => {
            client
                .tool(
                    "sessions_resume",
                    json!({"project":project,"exclude_session":exclude_session}),
                )
                .await?
        }
        Cmd::Reindex { db } => {
            anyhow::ensure!(db.is_file(), "expected existing database");
            analytics::reindex(&db::Db::open(&db)?)?
        }
        Cmd::AliasHost { db, from, to } => {
            anyhow::ensure!(db.is_file(), "expected existing database");
            json!({"sessions_updated":db::Db::open(&db)?.rename_host(&from,&to)?})
        }
        Cmd::Redact { db, apply } => {
            let path = db.unwrap_or_else(|| cfg.db_path.clone());
            redact::existing(&db::Db::open(&path)?, apply)?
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
                    v,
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
            replay_id,
            source,
            dry_run,
            limit,
        } => {
            backfill::run(
                &client,
                &source,
                limit.unwrap_or(usize::MAX),
                dry_run,
                replay_id.as_deref(),
            )
            .await?
        }
        Cmd::Consolidate { session, limit } => client.consolidate(session, limit).await?,
        Cmd::Status => {
            let mut stats=client.stats().await?;
            let mut pending=0;
            match std::fs::read_dir(&cfg.spool_dir) {
                Ok(files)=>for file in files {
                    if matches!(file?.path().extension().and_then(|e|e.to_str()),Some("sending"|"jsonl")) {pending+=1;}
                },
                Err(e) if e.kind()==std::io::ErrorKind::NotFound => (),
                Err(e)=>return Err(e.into())
            }
            stats["local_pending_files"]=json!(pending);
            stats
        },
        Cmd::Coverage => client.tool("sessions_query",json!({"sql":"SELECT host,agent,count(*) sessions,sum(event_count=0) empty_sessions,sum(turn_count>0) with_user_turns,sum(event_count) events,max(last_event_at) FILTER (WHERE event_count>0) latest_event_ms FROM sessions GROUP BY host,agent ORDER BY host,agent","limit":1000})).await?,
        Cmd::Usage {days} => {
            let stats=client.stats().await?;
            let since=now().saturating_sub(i64::from(days)*86400000);
            let sql=format!("SELECT host,agent,count(*) reports,sum(input_tokens) input_tokens,sum(output_tokens) output_tokens,sum(cache_read_tokens) cache_read_tokens,sum(cache_write_tokens) cache_write_tokens,sum(reasoning_tokens) reasoning_tokens,count(cost_usd) priced_reports,sum(cost_usd) reported_usd,sum(CASE WHEN agent='codex' THEN max(coalesce(input_tokens,0)-coalesce(cache_read_tokens,0),0) ELSE input_tokens END) uncached_input_tokens FROM event_usage JOIN sessions USING(session_id) WHERE ts_ms >= {since} AND coalesce(model,'')<>'<synthetic>' GROUP BY host,agent ORDER BY reported_usd DESC");
            let mut result=client.tool("sessions_query",json!({"sql":sql})).await?;
            result["historical_index_complete"]=json!(stats["usage_through_id"]==stats["usage_target_id"]);
            result
        },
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
