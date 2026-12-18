use crate::{config::Config, db::Db, models::*};
use anyhow::{Context, Result};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Deserialize, Serialize)]
struct L0Snapshot {
    written_at_ms: i64,
    entries: Vec<L0Entry>,
}

fn rebase_l0_entries(
    entries: Vec<L0Entry>,
    sampled_at_ms: Option<i64>,
    observed_at_ms: i64,
    round_trip: Duration,
) -> Vec<L0Entry> {
    // The server sampled during the request. Subtract the entire round trip,
    // rounded up, so time in flight never extends a fact's remaining lifetime.
    let elapsed_ms = i64::try_from(round_trip.as_nanos().div_ceil(1_000_000)).ok();
    let earliest_sample = elapsed_ms.and_then(|elapsed| observed_at_ms.checked_sub(elapsed));
    entries
        .into_iter()
        .filter_map(|mut entry| {
            if let Some(expiry) = entry.expires_at {
                let remaining = expiry.checked_sub(sampled_at_ms?)?;
                if remaining <= 0 {
                    return None;
                }
                entry.expires_at = Some(earliest_sample?.checked_add(remaining)?);
            }
            Some(entry)
        })
        .collect()
}

pub fn digest(data: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(data))
}
pub fn lock(path: &Path, wait: bool) -> Result<Option<File>> {
    fs::create_dir_all(path.parent().context("lock parent")?)?;
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)?;
    if wait {
        fs2::FileExt::lock_exclusive(&f)?
    } else {
        match fs2::FileExt::try_lock_exclusive(&f) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
            other => other?,
        }
    }
    Ok(Some(f))
}
pub fn atomic(path: &Path, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    let dir = path.parent().context("missing parent directory")?;
    fs::create_dir_all(dir)?;
    let mut f = tempfile::NamedTempFile::new_in(dir)?;
    write(f.as_file_mut())?;
    f.as_file().sync_all()?;
    f.persist(path)?;
    #[cfg(unix)]
    File::open(dir)?.sync_all()?;
    Ok(())
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Line {
    Session(SessionUpsert),
    Event(EventInput),
}
fn access_denied(err: &anyhow::Error) -> bool {
    err.downcast_ref::<reqwest::Error>()
        .and_then(reqwest::Error::status)
        .is_some_and(|s| matches!(s.as_u16(), 401 | 403))
}

fn read_spool(path: &Path) -> Result<Batch> {
    let mut batch = Batch::default();
    for line in BufReader::new(File::open(path)?).lines() {
        match serde_json::from_str(&line?)? {
            Line::Event(e) => batch.events.push(e),
            Line::Session(s) => batch.sessions.push(s),
        }
    }
    anyhow::ensure!(
        !batch.events.is_empty() || !batch.sessions.is_empty(),
        "empty spool file"
    );
    Ok(batch)
}

pub fn spool_append(c: &Config, b: Batch) -> Result<()> {
    if b.events.is_empty() && b.sessions.is_empty() {
        return Ok(());
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let path = c
        .spool_dir
        .join(format!("{stamp:032}-{}.jsonl", Uuid::new_v4()));
    atomic(&path, |f| {
        let mut w = std::io::BufWriter::new(f);
        for line in b
            .sessions
            .into_iter()
            .map(Line::Session)
            .chain(b.events.into_iter().map(|mut e| {
                e.dedupe_key
                    .get_or_insert_with(|| Uuid::new_v4().to_string());
                e.ts_ms.get_or_insert_with(now);
                Line::Event(e)
            }))
        {
            serde_json::to_writer(&mut w, &line)?;
            w.write_all(b"\n")?;
        }
        w.flush()?;
        Ok(())
    })
}
#[derive(Clone)]
pub struct Client {
    pub config: Config,
    http: tokio::sync::OnceCell<reqwest::Client>,
}
impl Client {
    pub fn new(config: Config) -> Self {
        Self {
            config,
            http: tokio::sync::OnceCell::new(),
        }
    }
    async fn local<T: Send + 'static>(
        &self,
        f: impl FnOnce(Db) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let p = self.config.db_path.clone();
        tokio::task::spawn_blocking(move || f(Db::open(&p)?)).await?
    }
    async fn request(
        &self,
        method: Method,
        path: &str,
        data: Option<impl Serialize>,
        query: &[(&str, &str)],
    ) -> Result<Value> {
        let mut req = self
            .http
            .get_or_try_init(|| async {
                reqwest::Client::builder()
                    .timeout(Duration::from_secs(120))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
            })
            .await?
            .request(
                method,
                format!("{}{path}", self.config.server_url.trim_end_matches('/')),
            )
            .query(query);
        if !self.config.token.is_empty() {
            req = req.bearer_auth(&self.config.token)
        }
        if let Some(v) = data {
            req = req.json(&v)
        }
        let mut res = req.send().await?;
        let status = res.status();
        if !status.is_success() {
            // Preserve the status for callers distinguishing rejection from outage.
            if matches!(status.as_u16(), 401 | 403 | 413)
                || (path == "/v1/events/batch" && matches!(status.as_u16(), 400 | 422))
            {
                res.error_for_status_ref()?;
            }
            anyhow::bail!(
                "server returned {status}: {}",
                res.text().await?.chars().take(400).collect::<String>()
            )
        }
        if path == "/v1/tools/cache_get" {
            let mut body = Vec::new();
            while let Some(chunk) = res.chunk().await? {
                anyhow::ensure!(
                    chunk.len() <= CACHE_PAGE_BYTES - body.len(),
                    "cache_get response exceeds the byte limit; update the bm server"
                );
                body.extend_from_slice(&chunk);
            }
            return Ok(serde_json::from_slice(&body)?);
        }
        Ok(res.json().await?)
    }
    pub async fn batch(&self, b: Batch) -> Result<Value> {
        if self.config.server_url.is_empty() {
            self.local(move |db| db.ingest(b)).await
        } else {
            self.request(Method::POST, "/v1/events/batch", Some(b), &[])
                .await
        }
    }
    pub async fn tool(&self, name: &str, args: Value) -> Result<Value> {
        if self.config.server_url.is_empty() {
            let name = name.to_owned();
            self.local(move |db| db.tool(&name, args)).await
        } else {
            let route = if name == "memory_describe" {
                "describe"
            } else {
                name
            };
            self.request(Method::POST, &format!("/v1/tools/{route}"), Some(args), &[])
                .await
        }
    }
    pub async fn stats(&self) -> Result<Value> {
        if self.config.server_url.is_empty() {
            self.local(|db| Db::stats(&db.conn()?)).await
        } else {
            self.request(Method::GET, "/v1/stats", None::<()>, &[])
                .await
        }
    }
    pub async fn consolidate(&self, s: Option<String>, limit: usize) -> Result<Value> {
        if self.config.server_url.is_empty() {
            let db = self.local(Ok).await?;
            crate::consolidator::run(&self.config, db, s, limit).await
        } else {
            self.request(
                Method::POST,
                "/v1/consolidate",
                Some(json!({"session":s,"limit":limit})),
                &[],
            )
            .await
        }
    }
    pub async fn l0(&self, project: &str) -> Result<String> {
        let result = self.fetch_l0(project).await;
        if result.as_ref().is_err_and(access_denied) {
            // Do not treat explicit revocation as offline access.
            let _ = fs::remove_file(self.cache_path(project));
        }
        result
    }
    async fn fetch_l0(&self, project: &str) -> Result<String> {
        let n = self.config.l0_max_chars;
        let (observed_at_ms, entries) = if self.config.server_url.is_empty() {
            let p = project.to_owned();
            let entries = self.local(move |db| db.l0_entries(&p, n)).await?;
            (now(), entries)
        } else {
            let started = Instant::now();
            let mut response = self
                .request(
                    Method::GET,
                    "/v1/l0/context",
                    None::<()>,
                    &[
                        ("project", project),
                        ("max_chars", &n.to_string()),
                        ("with_expiry", "true"),
                    ],
                )
                .await?;
            if let Some(entries) = response.as_object_mut().and_then(|v| v.remove("entries")) {
                let observed_at_ms = now();
                let entries = rebase_l0_entries(
                    serde_json::from_value(entries).context("invalid L0 entries")?,
                    response["sampled_at_ms"].as_i64(),
                    observed_at_ms,
                    started.elapsed(),
                );
                (observed_at_ms, entries)
            } else {
                // Older servers still render against live expiry. Their text is usable
                // immediately, but is unsafe to reuse without per-entry expiry.
                return Ok(response["context"]
                    .as_str()
                    .context("invalid L0 response")?
                    .chars()
                    .take(n)
                    .collect());
            }
        };
        let written_at_ms = now().max(observed_at_ms);
        let context = render_l0_entries(&entries, written_at_ms, n);
        if let Err(err) = self.write_cached_l0(project, entries, written_at_ms) {
            tracing::warn!(%err, "failed to persist L0 snapshot");
        }
        Ok(context)
    }
    fn cache_path(&self, p: &str) -> PathBuf {
        // Ignore older formats: text has no deadlines; v2 may use a server clock.
        self.config.cache_dir.join(format!(
            "l0-{}.v3.json",
            &digest(format!(
                "{}\0{}\0{}\0{}",
                self.config.server_url,
                self.config.db_path.display(),
                self.config.token,
                p
            ))[..32]
        ))
    }
    fn write_cached_l0(&self, p: &str, entries: Vec<L0Entry>, written_at_ms: i64) -> Result<()> {
        let bytes = serde_json::to_vec(&L0Snapshot {
            written_at_ms,
            entries,
        })?;
        atomic(&self.cache_path(p), |f| Ok(f.write_all(&bytes)?))
    }
    pub fn read_cached_l0(&self, p: &str) -> Option<(String, bool)> {
        self.read_cached_l0_at(p, now())
    }
    fn read_cached_l0_at(&self, p: &str, now_ms: i64) -> Option<(String, bool)> {
        use std::io::Read;
        let mut file = File::open(self.cache_path(p)).ok()?;
        let meta = file.metadata().ok()?;
        let age = meta.modified().ok()?.elapsed().ok()?;
        // Bound how stale a snapshot may be before it is ignored entirely.
        if age > self.config.l0_cache_max_stale() {
            return None;
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        let L0Snapshot {
            written_at_ms,
            entries,
        } = serde_json::from_slice(&bytes).ok()?;
        // Restoring or copying a file can reset mtime without refreshing the facts.
        let age = age.max(Duration::from_millis(
            now_ms.saturating_sub(written_at_ms).max(0) as u64,
        ));
        if age > self.config.l0_cache_max_stale() {
            return None;
        }
        // If the wall clock is now earlier than the snapshot, keep only durable
        // facts until a successful refresh establishes new deadlines.
        let now_ms = if now_ms < written_at_ms {
            i64::MAX
        } else {
            now_ms
        };
        let fresh = age <= self.config.l0_cache_ttl();
        // A refresh can refill the character budget with entries that didn't fit before.
        let has_expired = entries
            .iter()
            .any(|entry| entry.expires_at.is_some_and(|expiry| expiry <= now_ms));
        Some((
            render_l0_entries(&entries, now_ms, self.config.l0_max_chars),
            fresh && !has_expired,
        ))
    }
    pub async fn cached_l0(&self, p: &str) -> String {
        match tokio::time::timeout(self.config.timeout(), self.l0(p)).await {
            Ok(Ok(s)) => return s,
            Ok(Err(err)) if access_denied(&err) => return String::new(),
            _ => {}
        }
        self.read_cached_l0(p)
            .map(|(context, _)| context)
            .unwrap_or_default()
    }
    async fn send_spool(
        &self,
        paths: &[PathBuf],
        batch: Batch,
        failed: &mut std::collections::BTreeMap<PathBuf, anyhow::Error>,
    ) -> Result<usize> {
        let events = batch.events.len() as u64;
        match self.batch(batch).await {
            Ok(reply) => {
                anyhow::ensure!(
                    reply["inserted"].as_u64().is_some_and(|n| n <= events),
                    "invalid batch acknowledgement, retaining spool"
                );
                for path in paths {
                    fs::remove_file(path)?;
                }
                Ok(paths.len())
            }
            Err(err) => {
                let rejected = err
                    .downcast_ref::<reqwest::Error>()
                    .and_then(reqwest::Error::status)
                    .is_some_and(|s| matches!(s.as_u16(), 400 | 413 | 422));
                if !rejected
                    && (!self.config.server_url.is_empty()
                        || err.is::<rusqlite::Error>()
                        || err.is::<std::io::Error>())
                {
                    return Err(err);
                }
                // Isolate a rejected transaction without retrying network failures.
                if paths.len() == 1 {
                    failed.insert(paths[0].clone(), err);
                    return Ok(0);
                }
                let mut count = 0;
                for path in paths {
                    count += Box::pin(self.send_spool(
                        std::slice::from_ref(path),
                        read_spool(path)?,
                        failed,
                    ))
                    .await?;
                }
                Ok(count)
            }
        }
    }
    pub async fn spool_flush(&self) -> Result<usize> {
        self.flush(false).await
    }
    pub async fn flush(&self, background: bool) -> Result<usize> {
        let dir = &self.config.spool_dir;
        let mut failed = std::collections::BTreeMap::new();
        let mut flushed = 0;
        loop {
            let lock_path = dir.join("flush.lock");
            let _guard = loop {
                if let Some(file) = lock(&lock_path, false)? {
                    break file;
                }
                if background {
                    return Ok(flushed);
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            };
            let mut paths = vec![];
            for entry in fs::read_dir(dir)? {
                let p = entry?.path();
                if matches!(
                    p.extension().and_then(|s| s.to_str()),
                    Some("jsonl" | "sending")
                ) && !failed.contains_key(&p)
                {
                    paths.push(p)
                }
            }
            paths.sort();
            const MAX_BATCH_EVENTS: usize = 500;
            const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
            // The exclusive lock already claims the snapshot. Renaming .jsonl to
            // .sending could overwrite a recovered file with the same stem.
            let mut queue = Vec::new();
            let mut event_ids = std::collections::HashSet::<String>::new();
            let mut metadata_ids = std::collections::HashSet::<String>::new();
            let mut batch = Batch::default();
            let mut bytes = 0;
            for path in paths {
                let file = match read_spool(&path) {
                    Ok(file) => file,
                    Err(err) => {
                        failed.insert(path, err);
                        continue;
                    }
                };
                let len = fs::metadata(&path)?.len();
                // Replay and event timestamp checks govern metadata per session,
                // per transaction. Keep an upsert separate from other files'
                // events for that session, even if all those events are retries.
                let overlap = file
                    .sessions
                    .iter()
                    .any(|s| event_ids.contains(&s.session_id))
                    || file
                        .events
                        .iter()
                        .any(|e| metadata_ids.contains(&e.session_id));
                if !queue.is_empty()
                    && (overlap
                        || batch.events.len() + file.events.len() > MAX_BATCH_EVENTS
                        || bytes + len > MAX_BATCH_BYTES as u64)
                {
                    flushed += self
                        .send_spool(&queue, std::mem::take(&mut batch), &mut failed)
                        .await?;
                    queue.clear();
                    event_ids.clear();
                    metadata_ids.clear();
                    bytes = 0;
                }
                for e in &file.events {
                    if !event_ids.contains(&e.session_id) {
                        event_ids.insert(e.session_id.clone());
                    }
                }
                metadata_ids.extend(file.sessions.iter().map(|s| s.session_id.clone()));
                batch.events.extend(file.events);
                batch.sessions.extend(file.sessions);
                queue.push(path);
                bytes += len;
            }
            if !queue.is_empty() {
                flushed += self.send_spool(&queue, batch, &mut failed).await?;
            }
            drop(_guard);
            // A hook may have published after our snapshot, then seen the lock busy.
            // Recheck after unlocking so its worker or this one will drain the batch.
            let pending = fs::read_dir(dir)?.filter_map(Result::ok).any(|e| {
                !failed.contains_key(&e.path())
                    && matches!(
                        e.path().extension().and_then(|s| s.to_str()),
                        Some("jsonl" | "sending")
                    )
            });
            if !pending {
                if let Some((path, err)) = failed.first_key_value() {
                    anyhow::bail!("flushed {flushed} files, retained {} failed files, first failure at {}: {err}", failed.len(), path.display());
                }
                return Ok(flushed);
            }
        }
    }
}
pub fn kick() -> Result<()> {
    kick_with_refresh(None)
}
pub fn kick_with_refresh(refresh_l0: Option<&str>) -> Result<()> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.args(["flush", "--background"]);
    if let Some(project) = refresh_l0 {
        cmd.args(["--refresh-l0", project]);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    cmd.spawn()?;
    Ok(())
}

#[cfg(test)]
mod l0_cache_tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Client) {
        let dir = tempfile::tempdir().unwrap();
        let client = Client::new(Config {
            cache_dir: dir.path().to_path_buf(),
            spool_dir: dir.path().join("spool"),
            db_path: dir.path().join("test.db"),
            l0_cache_ttl_secs: 600,
            ..Config::default()
        });
        (dir, client)
    }

    fn entries(expiry: i64) -> Vec<L0Entry> {
        vec![
            L0Entry {
                text: "temporary [s:1-1]\n".into(),
                expires_at: Some(expiry),
            },
            L0Entry {
                text: "durable [s:2-2]\n".into(),
                expires_at: None,
            },
        ]
    }

    #[test]
    fn remote_deadlines_use_the_client_clock_without_extending_ttl() {
        let server_sample = 1_000_000;
        for offset in [-300_000, 300_000] {
            let observed = server_sample + offset + 100;
            let translated = rebase_l0_entries(
                entries(server_sample + 120_000),
                Some(server_sample),
                observed,
                Duration::from_millis(400),
            );
            let deadline = observed + 119_600;
            assert_eq!(translated[0].expires_at, Some(deadline));
            assert_eq!(
                render_l0_entries(&translated, observed, 100),
                "temporary [s:1-1]\ndurable [s:2-2]\n"
            );
            let (_dir, client) = fixture();
            client
                .write_cached_l0("fixture", translated, observed)
                .unwrap();
            assert!(client
                .read_cached_l0_at("fixture", deadline - 1)
                .unwrap()
                .0
                .contains("temporary"));
            assert_eq!(
                client.read_cached_l0_at("fixture", deadline).unwrap().0,
                "durable [s:2-2]\n"
            );
        }
    }

    #[test]
    fn remote_facts_without_a_safe_deadline_fail_closed() {
        for (sample, expiry, observed, elapsed) in [
            (None, 1000, 1000, Duration::ZERO),
            (Some(1000), 1000, 1000, Duration::ZERO),
            (Some(1000), 1001, 1000, Duration::from_micros(1_001)),
            (Some(i64::MIN), i64::MAX, 1000, Duration::ZERO),
            (Some(1), 2, i64::MAX, Duration::ZERO),
        ] {
            let translated = rebase_l0_entries(entries(expiry), sample, observed, elapsed);
            assert_eq!(
                render_l0_entries(&translated, observed, 100),
                "durable [s:2-2]\n"
            );
        }
    }

    #[test]
    fn warm_disk_cache_filters_at_the_expiry_boundary() {
        let (_dir, client) = fixture();
        client
            .write_cached_l0("fixture", entries(10_000), 9_000)
            .unwrap();

        assert_eq!(
            client.read_cached_l0_at("fixture", 9_999).unwrap(),
            ("temporary [s:1-1]\ndurable [s:2-2]\n".into(), true)
        );
        assert_eq!(
            client.read_cached_l0_at("fixture", 10_000).unwrap(),
            ("durable [s:2-2]\n".into(), false)
        );
        assert_eq!(
            client.read_cached_l0_at("fixture", 8_999).unwrap(),
            ("durable [s:2-2]\n".into(), false)
        );
    }

    #[test]
    fn snapshots_without_client_deadlines_are_not_read() {
        let (_dir, client) = fixture();
        let path = client.cache_path("fixture");
        let name = path.file_name().unwrap().to_str().unwrap();
        let stem = name.strip_suffix(".v3.json").unwrap();
        fs::write(path.with_file_name(format!("{stem}.txt")), "old context").unwrap();
        fs::write(
            path.with_file_name(format!("{stem}.v2.json")),
            serde_json::to_vec(&entries(i64::MAX)).unwrap(),
        )
        .unwrap();
        assert!(client.read_cached_l0("fixture").is_none());
    }

    #[tokio::test]
    async fn failed_backend_refresh_filters_expired_disk_entries() {
        let (dir, mut client) = fixture();
        // Opening a directory as a local database fails without network access.
        client.config.db_path = dir.path().to_path_buf();
        client
            .write_cached_l0("fixture", entries(now() - 1), now())
            .unwrap();
        assert_eq!(client.cached_l0("fixture").await, "durable [s:2-2]\n");
    }

    #[test]
    fn snapshots_respect_original_write_time_and_credentials() {
        let (_dir, mut client) = fixture();
        client
            .write_cached_l0("fixture", entries(i64::MAX), 1)
            .unwrap();
        assert!(client.read_cached_l0("fixture").is_none());
        client
            .write_cached_l0("fixture", entries(i64::MAX), now())
            .unwrap();
        assert!(client.read_cached_l0("fixture").is_some());
        client.config.token = "rotated".into();
        assert!(client.read_cached_l0("fixture").is_none());
    }

    #[tokio::test]
    async fn bad_files_survive_without_blocking_valid_neighbors() {
        let (_dir, client) = fixture();
        let dir = &client.config.spool_dir;
        fs::create_dir(dir).unwrap();
        let line = |key, kind| {
            json!({"event":{"event_type":kind, "content":key, "session_id":"s", "dedupe_key":key}})
                .to_string()
        };
        let damaged = format!("{}\n{{", line("partial", "user_message"));
        fs::write(dir.join("0.jsonl"), &damaged).unwrap();
        fs::write(dir.join("1.jsonl"), line("one", "user_message")).unwrap();
        fs::write(dir.join("1.sending"), line("two", "user_message")).unwrap();
        fs::write(dir.join("2.jsonl"), line("unknown", "bogus")).unwrap();
        fs::write(dir.join("3.jsonl"), line("three", "user_message")).unwrap();
        assert!(client
            .spool_flush()
            .await
            .unwrap_err()
            .to_string()
            .contains("retained 2"));
        assert_eq!(fs::read_to_string(dir.join("0.jsonl")).unwrap(), damaged);
        assert_eq!(client.stats().await.unwrap()["events"], 3);
        fs::write(dir.join("0.jsonl"), line("partial", "user_message")).unwrap();
        fs::write(dir.join("2.jsonl"), line("unknown", "user_message")).unwrap();
        assert_eq!(client.spool_flush().await.unwrap(), 2);
        assert_eq!(client.stats().await.unwrap()["events"], 5);
    }

    #[tokio::test]
    async fn denied_refresh_and_missing_ack_fail_closed() {
        let (_dir, mut client) = fixture();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        client.config.server_url = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new()
            .route(
                "/v1/l0/context",
                axum::routing::get(|| async { axum::http::StatusCode::FORBIDDEN }),
            )
            .route(
                "/v1/events/batch",
                axum::routing::post(|| async { axum::Json(json!({})) }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        client
            .write_cached_l0("fixture", entries(i64::MAX), now())
            .unwrap();
        assert_eq!(client.cached_l0("fixture").await, "");
        assert!(client.read_cached_l0("fixture").is_none());
        spool_append(
            &client.config,
            Batch {
                sessions: vec![SessionUpsert {
                    session_id: "s".into(),
                    ..Default::default()
                }],
                events: vec![],
            },
        )
        .unwrap();
        assert!(client
            .spool_flush()
            .await
            .unwrap_err()
            .to_string()
            .contains("acknowledgement"));
        client.config.server_url.clear();
        assert_eq!(client.spool_flush().await.unwrap(), 1);
        server.abort();
    }

    #[tokio::test]
    async fn replay_does_not_suppress_independent_session_update() {
        let (_dir, client) = fixture();
        let event = json!({"session_id":"s","event_type":"system_note","content":"once","dedupe_key":"one"});
        client
            .batch(serde_json::from_value(json!({"events":[event]})).unwrap())
            .await
            .unwrap();
        let dir = &client.config.spool_dir;
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("1.sending"), json!({"event":event}).to_string()).unwrap();
        fs::write(
            dir.join("2.jsonl"),
            json!({"session":{"session_id":"s","project":"current"}}).to_string(),
        )
        .unwrap();
        fs::write(dir.join("3.jsonl"), json!({"event":event}).to_string()).unwrap();
        assert_eq!(client.spool_flush().await.unwrap(), 3);
        let sessions = client.tool("sessions_list", json!({})).await.unwrap();
        assert_eq!(sessions[0]["project"], "current");
        assert_eq!(sessions[0]["event_count"], 1);
    }

    #[test]
    #[ignore = "native filesystem latency measurement"]
    fn spool_append_latency() {
        let (_dir, client) = fixture();
        let batch: Batch = serde_json::from_value(json!({
            "sessions":[{"session_id":"s","agent":"codex","project":"fixture"}],
            "events":[{"session_id":"s","event_type":"user_message","content":"Find the last decision.","metadata":{"prompt":"Find the last decision."}}]
        })).unwrap();
        let mut samples = Vec::new();
        for _ in 0..1000 {
            let input = batch.clone();
            let start = Instant::now();
            spool_append(&client.config, input).unwrap();
            samples.push(start.elapsed());
        }
        samples.sort_unstable();
        println!(
            "spool_append n=1000 p50={:?} p95={:?} p99={:?}",
            samples[499], samples[949], samples[989]
        );
        assert_eq!(
            fs::read_dir(&client.config.spool_dir).unwrap().count(),
            1000
        );
    }
}
