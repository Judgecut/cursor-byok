CREATE TABLE cursor_upload_admissions
(
    id INTEGER PRIMARY KEY,
    host TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    bytes INTEGER NOT NULL CHECK (bytes >= 0)
);

CREATE INDEX cursor_upload_admissions_host_time ON cursor_upload_admissions(host, at_ms);
CREATE INDEX cursor_upload_admissions_time ON cursor_upload_admissions(at_ms);

CREATE TABLE cursor_upload_blocks
(
    id INTEGER PRIMARY KEY,
    host TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    retry_at_ms INTEGER NOT NULL,
    attempted_bytes INTEGER NOT NULL,
    limit_bytes INTEGER NOT NULL,
    reason TEXT NOT NULL
);

CREATE INDEX cursor_upload_blocks_host_time ON cursor_upload_blocks(host, at_ms DESC);
CREATE INDEX cursor_upload_blocks_time ON cursor_upload_blocks(at_ms DESC);
