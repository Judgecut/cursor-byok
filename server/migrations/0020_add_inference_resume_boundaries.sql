CREATE TABLE inference_resume_boundaries
(
    conversation_id TEXT NOT NULL,
    history_hash BLOB NOT NULL CHECK (length(history_hash) = 32),
    PRIMARY KEY (conversation_id, history_hash)
) WITHOUT ROWID;
