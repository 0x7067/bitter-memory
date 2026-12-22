use crate::{config::Config, db::Db, models::*, ui};
use axum::{
    extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State},
    http::{
        header::{CACHE_CONTROL, CONTENT_TYPE},
        StatusCode,
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, time::Duration};
use subtle::ConstantTimeEq;
#[derive(Clone)]
struct App {
    db: Db,
    c: Config,
}
type Api = Result<Json<Value>, (StatusCode, Json<Value>)>;
fn err(e: anyhow::Error) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":e.to_string()})),
    )
}
async fn page() -> Html<&'static str> {
    Html(include_str!("../ui/index.html"))
}
async fn asset(Path(name): Path<String>) -> Response {
    let (kind, body) = match name.as_str() {
        "app.js" => ("text/javascript", include_str!("../ui/app.js")),
        "app.css" => ("text/css", include_str!("../ui/app.css")),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    // The page and its assets ship in one binary, so never mix versions.
    ([(CONTENT_TYPE, kind), (CACHE_CONTROL, "no-cache")], body).into_response()
}
fn is_tailnet_peer(addr: SocketAddr) -> bool {
    match addr.ip() {
        std::net::IpAddr::V4(v4) => {
            let octets = v4.octets();
            octets[0] == 100 && (64..=127).contains(&octets[1])
        }
        std::net::IpAddr::V6(_) => false,
    }
}
/// Tailnet peers get the UI token automatically. LAN, loopback and proxied
/// public requests must still paste the token.
async fn ui_token(
    State(s): State<App>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
) -> Result<Json<Value>, StatusCode> {
    if !is_tailnet_peer(addr) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(Json(json!({"token": s.c.token})))
}
async fn work(s: App, f: impl FnOnce(Db) -> anyhow::Result<Value> + Send + 'static) -> Api {
    tokio::task::spawn_blocking(move || f(s.db))
        .await
        .map_err(|e| err(e.into()))?
        .map(Json)
        .map_err(err)
}
async fn auth(State(s): State<App>, r: Request, next: Next) -> Response {
    if !s.c.token.is_empty() {
        let ok = r
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .is_some_and(|v| {
                bool::from(Sha256::digest(v).ct_eq(&Sha256::digest(s.c.token.as_bytes())))
            });
        if !ok {
            return StatusCode::UNAUTHORIZED.into_response();
        }
    }
    next.run(r).await
}
#[derive(Default, Deserialize)]
struct ContextParams {
    project: Option<String>,
    max_chars: Option<usize>,
    with_expiry: Option<bool>,
}
#[derive(Deserialize)]
struct Consolidate {
    session: Option<String>,
    limit: Option<usize>,
}
pub async fn serve(c: Config, bind: std::net::SocketAddr) -> anyhow::Result<()> {
    anyhow::ensure!(
        bind.ip().is_loopback() || !c.token.is_empty(),
        "a token is required for a non-loopback listener"
    );
    let app = App {
        db: Db::open(&c.db_path)?,
        c: c.clone(),
    };
    let listener = tokio::net::TcpListener::bind(bind).await?;
    if !c.llm_url.is_empty() {
        let s = app.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(s.c.consolidate_interval_secs.max(1))).await;
                if let Err(err) = crate::consolidator::run_before(
                    &s.c,
                    s.db.clone(),
                    None,
                    s.c.consolidate_batch,
                    now().saturating_sub(
                        i64::try_from(s.c.consolidate_interval_secs.saturating_mul(1000))
                            .unwrap_or(i64::MAX),
                    ),
                )
                .await
                {
                    tracing::warn!(%err,"background consolidation failed")
                }
            }
        });
    }
    // The UI's week view reads index pages spread over a large file, which takes
    // many seconds from a cold disk. Reading them now and then keeps them cached.
    let db = app.db.clone();
    tokio::spawn(async move {
        loop {
            let db = db.clone();
            let week = move || crate::ui::fleet(&db, crate::ui::Fleet { hours: Some(168) });
            if let Ok(Err(err)) = tokio::task::spawn_blocking(week).await {
                tracing::warn!(%err,"reading recent activity for the UI failed")
            }
            tokio::time::sleep(Duration::from_secs(300)).await;
        }
    });
    let routes = Router::new()
        .route(
            "/v1/stats",
            get(|State(s): State<App>| work(s, |db| Db::stats(&db.conn()?))),
        )
        .route(
            "/v1/events/batch",
            post(|State(s): State<App>, Json(b): Json<Batch>| work(s, move |db| db.ingest(b))),
        )
        .route(
            "/v1/sessions/upsert",
            post(|State(s): State<App>, Json(v): Json<SessionUpsert>| {
                work(s, move |db| {
                    db.ingest(Batch {
                        sessions: vec![v],
                        events: vec![],
                    })
                })
            }),
        )
        .route(
            "/v1/l0/context",
            get(|State(s): State<App>, Query(p): Query<ContextParams>| {
                let n = p
                    .max_chars
                    .unwrap_or(s.c.l0_max_chars)
                    .min(s.c.l0_max_chars);
                work(s, move |db| {
                    let (sampled_at_ms, entries) =
                        db.sample_l0(&p.project.unwrap_or_default(), n)?;
                    if p.with_expiry == Some(true) {
                        Ok(json!({"sampled_at_ms": sampled_at_ms, "entries": entries}))
                    } else {
                        Ok(json!({"context": render_l0_entries(&entries, now(), n)}))
                    }
                })
            }),
        )
        .route(
            "/v1/tools/{name}",
            post(
                |State(s): State<App>, Path(n): Path<String>, Json(a): Json<Value>| {
                    work(s, move |db| db.tool(&n, a))
                },
            ),
        )
        .route(
            "/v1/ui/sessions",
            get(|State(s): State<App>, Query(p): Query<ui::Sessions>| {
                work(s, move |db| ui::sessions(&db, p))
            }),
        )
        .route(
            "/v1/ui/session",
            get(|State(s): State<App>, Query(p): Query<ui::Session>| {
                work(s, move |db| ui::session(&db, p))
            }),
        )
        .route(
            "/v1/ui/fleet",
            get(|State(s): State<App>, Query(p): Query<ui::Fleet>| {
                work(s, move |db| ui::fleet(&db, p))
            }),
        )
        .route(
            "/v1/ui/find",
            get(|State(s): State<App>, Query(p): Query<ui::Find>| {
                work(s, move |db| ui::find(&db, p))
            }),
        )
        .route(
            "/v1/consolidate",
            post(
                |State(s): State<App>, Json(p): Json<Consolidate>| async move {
                    crate::consolidator::run(&s.c, s.db, p.session, p.limit.unwrap_or(8))
                        .await
                        .map(Json)
                        .map_err(err)
                },
            ),
        )
        .layer(DefaultBodyLimit::max(128 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), auth))
        .route("/", get(page))
        .route("/ui", get(page))
        .route("/ui/", get(page))
        .route("/ui/token", get(ui_token))
        .route("/ui/{asset}", get(asset))
        .route("/health", get(|| async { Json(json!({"ok":true})) }))
        .with_state(app);
    tracing::info!(addr=%listener.local_addr()?,"serving bitter-memory");
    axum::serve(
        listener,
        routes.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async {
        #[cfg(unix)]
        {
            if let Ok(mut term) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
                return;
            }
        }
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tailnet_peer_check_is_limited_to_cgnat_range() {
        assert!(is_tailnet_peer("100.64.0.1:1234".parse().unwrap()));
        assert!(is_tailnet_peer("100.127.255.254:1".parse().unwrap()));
        assert!(!is_tailnet_peer("100.63.255.255:1".parse().unwrap()));
        assert!(!is_tailnet_peer("100.128.0.1:1".parse().unwrap()));
        assert!(!is_tailnet_peer("127.0.0.1:1".parse().unwrap()));
        assert!(!is_tailnet_peer("192.168.3.34:1".parse().unwrap()));
        assert!(!is_tailnet_peer("[::1]:1".parse().unwrap()));
    }
}
