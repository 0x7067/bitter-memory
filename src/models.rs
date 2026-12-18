use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
pub fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
pub const EVENT_TYPES: &[&str] = &[
    "user_message",
    "assistant_message",
    "tool_call",
    "tool_result",
    "system_note",
    "compaction",
    "outcome",
    "error",
];
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionUpsert {
    pub session_id: String,
    pub host: String,
    pub agent: String,
    pub project: String,
    pub cwd: String,
    pub branch: String,
    pub title: String,
    pub started_at: Option<i64>,
    pub tags: Option<Vec<String>>,
    pub metadata: Option<Value>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventInput {
    pub session_id: String,
    pub event_type: String,
    pub content: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub tool_name: String,
    pub ts_ms: Option<i64>,
    pub seq: Option<i64>,
    pub dedupe_key: Option<String>,
    #[serde(default)]
    pub metadata: Value,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Batch {
    #[serde(default)]
    pub sessions: Vec<SessionUpsert>,
    pub events: Vec<EventInput>,
}
#[derive(Deserialize, Serialize)]
pub struct EventRecord {
    pub id: i64,
    pub seq: i64,
    pub session_id: String,
    pub content: String,
    pub event_type: String,
    pub role: String,
    pub tool_name: String,
    pub ts_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata_json: Option<String>,
    pub dedupe_key: Option<String>,
}
#[derive(Deserialize, Serialize)]
pub struct EpisodeRecord {
    pub topic: String,
    pub summary: String,
    #[serde(default)]
    pub entities: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub decisions: Vec<String>,
    // Advisory only: the consolidator authoritatively sets the episode range
    // from the window it supplied, so a model that omits or misreports these
    // must not fail the whole consolidation.
    #[serde(default)]
    pub from_seq: i64,
    #[serde(default)]
    pub to_seq: i64,
}
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct L2Ref {
    pub session_id: String,
    pub from_seq: i64,
    pub to_seq: i64,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct L0Entry {
    pub text: String,
    pub expires_at: Option<i64>,
}

pub(crate) fn render_l0_entries(entries: &[L0Entry], now_ms: i64, max_chars: usize) -> String {
    entries
        .iter()
        .filter(|entry| entry.expires_at.is_none_or(|expiry| expiry > now_ms))
        .flat_map(|entry| entry.text.chars())
        .take(max_chars)
        .collect()
}

#[derive(Deserialize, Serialize)]
pub struct HotCacheEntry {
    pub id: i64,
    pub scope: String,
    pub key: String,
    pub value: String,
    pub refs: Vec<L2Ref>,
    pub evidence_at: i64,
    pub expires_at: Option<i64>,
    pub access_count: i64,
}
macro_rules! payload{($name:ident{$($key:ident:$ty:ty),*})=>{#[derive(Deserialize,Serialize,JsonSchema)]#[serde(deny_unknown_fields)]pub struct $name{$(pub $key:$ty),*}}}
payload!(Describe {});
payload!(Resume{project:String,exclude_session:Option<String>,limit:Option<usize>});
payload!(List{agent:Option<String>,host:Option<String>,project:Option<String>,from_ts:Option<i64>,to_ts:Option<i64>,limit:Option<usize>,offset:Option<usize>});
#[derive(Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "lowercase")]
pub enum Layer {
    #[default]
    Events,
    Sessions,
    Episodes,
}
payload!(Search{query:String,layer:Option<Layer>,project:Option<String>,agent:Option<String>,host:Option<String>,from_ts:Option<i64>,to_ts:Option<i64>,limit:Option<usize>});
payload!(Read{session_id:String,from_seq:Option<i64>,to_seq:Option<i64>,max_chars:Option<usize>,content_offset:Option<usize>,include_metadata:Option<bool>,limit:Option<usize>});
payload!(Query{sql:String,limit:Option<usize>});
pub const CACHE_PAGE_BYTES: usize = 8192;
#[derive(Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Get {
    /// global, or project:<name> (includes global).
    pub scope: Option<String>,
    /// Project name, shorthand for scope=project:<name>.
    pub project: Option<String>,
    /// Exact, case-sensitive key.
    pub key: Option<String>,
    /// Literal, case-sensitive key prefix.
    pub prefix: Option<String>,
    /// Page size, default 10, clamped to 1–50.
    pub limit: Option<usize>,
    /// next_cursor from the previous page, with the same filters.
    pub cursor: Option<String>,
}
payload!(Set{scope:String,key:String,value:String,refs:Vec<L2Ref>,ttl_seconds:Option<i64>});
payload!(Invalidate{scope:String,key:String,event_id:Option<i64>,reason:Option<String>});
#[derive(Serialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub truncated: bool,
}
pub fn tools() -> Vec<Value> {
    macro_rules! tool{($name:literal,$ty:ty,$desc:literal)=>{json!({"name":$name,"description":$desc,"inputSchema":schemars::schema_for!($ty)})}}
    vec![
 tool!("memory_describe",Describe,"Inspect the schema, fleet coverage, event types and sample records before planning a retrieval."),
 tool!("sessions_resume",Resume,"Resume a project. Get the latest episode and cited user, assistant, error and outcome excerpts from the last 80 events of each recent session. Exclude the current session. Verify with sessions_read."),
 tool!("sessions_list",List,"Browse L1 session metadata by agent, host, project or epoch-millisecond window. Follow a session ID into sessions_read."),
 tool!("sessions_search",Search,"Find BM25-ranked evidence. Choose events for verbatim L2 hits, or episodes/sessions for L1 pointers. Read neighboring sequence numbers before citing."),
 tool!("sessions_read",Read,"Read a bounded inclusive range of verbatim L2 events. Use session_id and seq as citations."),
 tool!("sessions_query",Query,"Run a bounded read-only SQLite SELECT, WITH or EXPLAIN to aggregate fleet evidence. Use event_usage for reported tokens and USD cost. Check usage_progress for historical coverage. Filter events by ts_ms for indexed analytics. Use memory_describe to inspect tables; query active_hot_cache (not raw hot_cache) for live L0 facts."),
 tool!("cache_get",Get,"Look up active L0 facts by exact key or literal key prefix. Returns a bounded page (default 10, at most 8 KiB of JSON), pinned facts first. Project scope includes global facts. Follow next_cursor with the same filters only if needed; oversized entries are omitted. Verify relevant L2 citations."),
 tool!("cache_set",Set,"Pin or replace a concise durable fact in global or project:<name>. Supply supporting L2 ranges and optionally a TTL in seconds."),
 tool!("cache_invalidate",Invalidate,"Retire an obsolete L0 fact. Link the contradicting L2 event by global event_id and explain the reason.")]
}
