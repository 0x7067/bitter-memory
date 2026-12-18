CREATE TABLE sessions (
    session_id TEXT PRIMARY KEY NOT NULL,
    host TEXT NOT NULL,
    agent TEXT NOT NULL,
    project TEXT NOT NULL DEFAULT '',
    cwd TEXT NOT NULL DEFAULT '',
    branch TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    started_at INTEGER NOT NULL,
    last_event_at INTEGER NOT NULL,
    event_count INTEGER NOT NULL DEFAULT 0,
    turn_count INTEGER NOT NULL DEFAULT 0,
    tags_json TEXT NOT NULL DEFAULT '[]',
    summary TEXT NOT NULL DEFAULT '',
    summary_through_seq INTEGER NOT NULL DEFAULT 0,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    updated_at INTEGER NOT NULL
);

CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    seq INTEGER NOT NULL CHECK(seq>0),
    dedupe_key TEXT UNIQUE,
    ts_ms INTEGER NOT NULL,
    event_type TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT '',
    tool_name TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    UNIQUE(session_id,seq)
);

CREATE TABLE episodes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(session_id),
    from_seq INTEGER NOT NULL,
    to_seq INTEGER NOT NULL,
    topic TEXT NOT NULL,
    summary TEXT NOT NULL,
    entities_json TEXT NOT NULL DEFAULT '[]',
    files_json TEXT NOT NULL DEFAULT '[]',
    decisions_json TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL,
    UNIQUE(session_id,from_seq,to_seq)
);

CREATE TABLE hot_cache (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    scope TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    refs_json TEXT NOT NULL,
    access_count INTEGER NOT NULL DEFAULT 1,
    last_accessed_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    evidence_at INTEGER NOT NULL DEFAULT 0,
    expires_at INTEGER,
    invalidated_at INTEGER,
    invalidated_by_event_id INTEGER REFERENCES events(id),
    invalidation_reason TEXT NOT NULL DEFAULT '',
    source TEXT NOT NULL DEFAULT 'agent'
);

CREATE VIEW active_hot_cache AS
SELECT id, scope, key, value, refs_json, access_count, last_accessed_at,
       created_at, updated_at, evidence_at, expires_at, source
FROM hot_cache
WHERE invalidated_at IS NULL
  AND (expires_at IS NULL OR expires_at > CAST(round(unixepoch('now','subsec') * 1000) AS INTEGER));

CREATE UNIQUE INDEX active_cache_key ON hot_cache(scope,key) WHERE invalidated_at IS NULL;
CREATE INDEX active_cache_order ON hot_cache(scope, evidence_at DESC, id DESC) WHERE invalidated_at IS NULL;
CREATE INDEX sessions_recent ON sessions(last_event_at DESC);
CREATE VIRTUAL TABLE events_fts USING fts5(content, tool_name, event_type, session_id,content='events',content_rowid='rowid',tokenize='porter unicode61');
CREATE TRIGGER events_ai AFTER INSERT ON events
BEGIN
    INSERT INTO events_fts(rowid,content, tool_name, event_type, session_id) VALUES(new.rowid,new.content, new.tool_name, new.event_type, new.session_id);
END;
CREATE TRIGGER events_ad AFTER DELETE ON events
BEGIN
    INSERT INTO events_fts(events_fts,rowid,content, tool_name, event_type, session_id) VALUES('delete',old.rowid,old.content, old.tool_name, old.event_type, old.session_id);
END;
CREATE TRIGGER events_au AFTER UPDATE OF content, tool_name, event_type, session_id ON events
BEGIN
    INSERT INTO events_fts(events_fts,rowid,content, tool_name, event_type, session_id) VALUES('delete',old.rowid,old.content, old.tool_name, old.event_type, old.session_id);
    INSERT INTO events_fts(rowid,content, tool_name, event_type, session_id) VALUES(new.rowid,new.content, new.tool_name, new.event_type, new.session_id);
END;
CREATE VIRTUAL TABLE sessions_fts USING fts5(title, project, tags_json, summary, cwd, agent, host,content='sessions',content_rowid='rowid',tokenize='porter unicode61');
CREATE TRIGGER sessions_ai AFTER INSERT ON sessions
BEGIN
    INSERT INTO sessions_fts(rowid,title, project, tags_json, summary, cwd, agent, host) VALUES(new.rowid,new.title, new.project, new.tags_json, new.summary, new.cwd, new.agent, new.host);
END;
CREATE TRIGGER sessions_ad AFTER DELETE ON sessions
BEGIN
    INSERT INTO sessions_fts(sessions_fts,rowid,title, project, tags_json, summary, cwd, agent, host) VALUES('delete',old.rowid,old.title, old.project, old.tags_json, old.summary, old.cwd, old.agent, old.host);
END;
CREATE TRIGGER sessions_au AFTER UPDATE OF title, project, tags_json, summary, cwd, agent, host ON sessions
BEGIN
    INSERT INTO sessions_fts(sessions_fts,rowid,title, project, tags_json, summary, cwd, agent, host) VALUES('delete',old.rowid,old.title, old.project, old.tags_json, old.summary, old.cwd, old.agent, old.host);
    INSERT INTO sessions_fts(rowid,title, project, tags_json, summary, cwd, agent, host) VALUES(new.rowid,new.title, new.project, new.tags_json, new.summary, new.cwd, new.agent, new.host);
END;
CREATE VIRTUAL TABLE episodes_fts USING fts5(topic, summary, entities_json, files_json, decisions_json,content='episodes',content_rowid='rowid',tokenize='porter unicode61');
CREATE TRIGGER episodes_ai AFTER INSERT ON episodes
BEGIN
    INSERT INTO episodes_fts(rowid,topic, summary, entities_json, files_json, decisions_json) VALUES(new.rowid,new.topic, new.summary, new.entities_json, new.files_json, new.decisions_json);
END;
CREATE TRIGGER episodes_ad AFTER DELETE ON episodes
BEGIN
    INSERT INTO episodes_fts(episodes_fts,rowid,topic, summary, entities_json, files_json, decisions_json) VALUES('delete',old.rowid,old.topic, old.summary, old.entities_json, old.files_json, old.decisions_json);
END;
CREATE TRIGGER episodes_au AFTER UPDATE OF topic, summary, entities_json, files_json, decisions_json ON episodes
BEGIN
    INSERT INTO episodes_fts(episodes_fts,rowid,topic, summary, entities_json, files_json, decisions_json) VALUES('delete',old.rowid,old.topic, old.summary, old.entities_json, old.files_json, old.decisions_json);
    INSERT INTO episodes_fts(rowid,topic, summary, entities_json, files_json, decisions_json) VALUES(new.rowid,new.topic, new.summary, new.entities_json, new.files_json, new.decisions_json);
END;
