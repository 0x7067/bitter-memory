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
    http: reqwest::Client,
}
impl Client {
    pub fn new(config: Config) -> Result<Self> {
        Ok(Self {
            config,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(120))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
        })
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
        data: Option<Value>,
        query: &[(&str, &str)],
    ) -> Result<Value> {
        let mut req = self
            .http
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
            self.request(
                Method::POST,
                "/v1/events/batch",
                Some(serde_json::to_value(b)?),
                &[],
            )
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
            self.request(Method::GET, "/v1/stats", None, &[]).await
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
                    None,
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
        self.write_cached_l0(project, entries, written_at_ms)?;
        Ok(context)
    }
    fn cache_path(&self, p: &str) -> PathBuf {
        // Ignore older formats: text has no deadlines; v2 may use a server clock.
        self.config.cache_dir.join(format!(
            "l0-{}.v3.json",
            &digest(format!(
                "{}\0{}\0{}",
                self.config.server_url,
                self.config.db_path.display(),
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
        if let Ok(Ok(s)) = tokio::time::timeout(self.config.timeout(), self.l0(p)).await {
            return s;
        }
        self.read_cached_l0(p)
            .map(|(context, _)| context)
            .unwrap_or_default()
    }
    pub async fn spool_flush(&self) -> Result<usize> {
        self.flush(false).await
    }
    pub async fn flush(&self, background: bool) -> Result<usize> {
        let dir = &self.config.spool_dir;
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
                ) {
                    paths.push(p)
                }
            }
            paths.sort();
            const MAX_BATCH_EVENTS: usize = 500;
            const MAX_BATCH_BYTES: usize = 4 * 1024 * 1024;
            let mut count = 0;
            let mut batch = Batch::default();
            let mut claimed: Vec<PathBuf> = Vec::new();
            let mut batch_bytes = 0usize;
            for p in paths {
                let claim = p.with_extension("sending");
                if p != claim {
                    fs::rename(p, &claim)?
                }
                let file_len = fs::metadata(&claim).map(|m| m.len() as usize).unwrap_or(0);
                if !claimed.is_empty()
                    && (batch.events.len() >= MAX_BATCH_EVENTS
                        || batch_bytes + file_len > MAX_BATCH_BYTES)
                {
                    self.batch(std::mem::take(&mut batch)).await?;
                    for c in claimed.drain(..) {
                        fs::remove_file(c)?;
                        count += 1;
                    }
                    batch_bytes = 0;
                }
                for line in BufReader::new(File::open(&claim)?).lines() {
                    match serde_json::from_str(&line?)? {
                        Line::Event(e) => batch.events.push(e),
                        Line::Session(s) => batch.sessions.push(s),
                    }
                }
                batch_bytes += file_len;
                claimed.push(claim);
            }
            if !claimed.is_empty() {
                self.batch(batch).await?;
                for c in claimed {
                    fs::remove_file(c)?;
                    count += 1;
                }
            }
            flushed += count;
            drop(_guard);
            // A hook may have published after our snapshot, then seen the lock busy.
            // Recheck after unlocking so its worker or this one will drain the batch.
            let pending = fs::read_dir(dir)?.filter_map(Result::ok).any(|e| {
                matches!(
                    e.path().extension().and_then(|s| s.to_str()),
                    Some("jsonl" | "sending")
                )
            });
            if !pending {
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
            db_path: dir.path().join("test.db"),
            l0_cache_ttl_secs: 600,
            ..Config::default()
        })
        .unwrap();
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
}
