use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server_url: String,
    pub token: String,
    pub host: String,
    pub db_path: PathBuf,
    pub spool_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub llm_url: String,
    pub llm_api_key: String,
    pub llm_model: String,
    pub consolidate_interval_secs: u64,
    /// Most model calls the background summarizer makes per interval.
    pub consolidate_batch: usize,
    pub l0_max_chars: usize,
    pub l0_cache_ttl_secs: u64,
    pub l0_cache_max_stale_secs: u64,
    pub hook_timeout_ms: u64,
}
impl Default for Config {
    fn default() -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        let data = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("bitter-memory");
        let cache_dir = env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".cache"))
            .join("bitter-memory");
        Self {
            server_url: String::new(),
            token: String::new(),
            host: hostname::get()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            db_path: data.join("memory.db"),
            spool_dir: data.join("spool"),
            cache_dir,
            llm_url: String::new(),
            llm_api_key: String::new(),
            llm_model: "local-model".into(),
            consolidate_interval_secs: 300,
            consolidate_batch: 8,
            l0_max_chars: 6000,
            l0_cache_ttl_secs: 60,
            l0_cache_max_stale_secs: 3600,
            hook_timeout_ms: 1500,
        }
    }
}
impl Config {
    pub fn path() -> Result<PathBuf> {
        Ok(env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or(
                dirs::home_dir()
                    .context("home directory unavailable")?
                    .join(".config"),
            )
            .join("bitter-memory/config.toml"))
    }
    pub fn load() -> Result<Self> {
        let mut c: Self = match fs::read_to_string(Self::path()?) {
            Ok(s) => toml::from_str(&s).context("invalid bitter-memory config")?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e.into()),
        };
        macro_rules! overrides {($($field:ident),*)=>{$(if let Ok(v)=env::var(concat!("BM_",stringify!($field)).to_uppercase()){c.$field=v.parse().with_context(|| concat!("invalid ",stringify!($field)))?;})*}}
        overrides!(
            server_url,
            token,
            db_path,
            host,
            llm_url,
            llm_api_key,
            llm_model,
            consolidate_interval_secs,
            consolidate_batch,
            l0_max_chars,
            l0_cache_ttl_secs,
            l0_cache_max_stale_secs,
            hook_timeout_ms
        );
        for p in [&mut c.db_path, &mut c.spool_dir, &mut c.cache_dir] {
            if let Ok(rest) = p.strip_prefix("~") {
                *p = dirs::home_dir().context("missing home")?.join(rest);
            }
        }
        Ok(c)
    }
    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.hook_timeout_ms.max(1))
    }
    pub fn l0_cache_ttl(&self) -> Duration {
        Duration::from_secs(self.l0_cache_ttl_secs)
    }
    pub fn l0_cache_max_stale(&self) -> Duration {
        Duration::from_secs(self.l0_cache_max_stale_secs.max(self.l0_cache_ttl_secs))
    }
    pub fn state(&self, name: &str) -> PathBuf {
        self.spool_dir.parent().unwrap_or(Path::new(".")).join(name)
    }
}
