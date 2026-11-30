CREATE TABLE cursor_request_log_sessions
(
    id TEXT PRIMARY KEY,
    started_at_ms INTEGER NOT NULL,
    heartbeat_at_ms INTEGER NOT NULL,
    ended_at_ms INTEGER,
    dropped_events INTEGER NOT NULL CHECK (dropped_events >= 0),
    first_loss_at_ms INTEGER,
    last_loss_at_ms INTEGER
);

CREATE TABLE cursor_request_logs
(
    id TEXT PRIMARY KEY,
    parent_id TEXT,
    session_id TEXT NOT NULL REFERENCES cursor_request_log_sessions(id),
    started_at_ms INTEGER NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('proxy_direct', 'proxy_local', 'backend_forward', 'backend_direct')),
    kind TEXT NOT NULL CHECK (kind IN ('http', 'connect', 'websocket')),
    host TEXT,
    port INTEGER CHECK (port BETWEEN 0 AND 65535),
    method TEXT,
    route TEXT,
    outcome TEXT NOT NULL CHECK (outcome IN ('pending', 'headers', 'connected', 'intercepted', 'completed', 'failed', 'interrupted')),
    status INTEGER CHECK (status BETWEEN 100 AND 999),
    headers_ms INTEGER,
    connected_ms INTEGER,
    duration_ms INTEGER,
    error_category TEXT,
    uploaded_bytes INTEGER,
    downloaded_bytes INTEGER,
    model_key TEXT,
    model_key_kind TEXT CHECK (model_key_kind IN ('cursor_request', 'call')),
    revision INTEGER NOT NULL CHECK (revision >= 0)
);

CREATE INDEX cursor_request_logs_time ON cursor_request_logs(started_at_ms DESC, id DESC);
CREATE INDEX cursor_request_logs_host_time ON cursor_request_logs(host, started_at_ms DESC, id DESC);
CREATE INDEX cursor_request_logs_parent ON cursor_request_logs(parent_id, started_at_ms, id);
CREATE INDEX cursor_request_logs_session ON cursor_request_logs(session_id);

CREATE TABLE cursor_request_log_retention
(
    id INTEGER PRIMARY KEY CHECK (id = 1),
    pruned_through_ms INTEGER
);

INSERT INTO cursor_request_log_retention (id, pruned_through_ms) VALUES (1, NULL);
