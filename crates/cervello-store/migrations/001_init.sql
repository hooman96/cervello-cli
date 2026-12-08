-- The `json` column holds the full contract object; other columns are indexes.
CREATE TABLE IF NOT EXISTS checkpoints (
    id          TEXT PRIMARY KEY,
    repo_root   TEXT NOT NULL,
    base_commit TEXT NOT NULL,
    head_commit TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    json        TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS reviews (
    id                TEXT PRIMARY KEY,
    checkpoint_id     TEXT NOT NULL REFERENCES checkpoints(id),
    repo_root         TEXT NOT NULL,
    strategy          TEXT NOT NULL,
    provider          TEXT NOT NULL,
    model_id          TEXT NOT NULL,
    prompt_version    TEXT NOT NULL,
    config_hash       TEXT NOT NULL,
    state             TEXT NOT NULL,
    prompt_tokens     INTEGER NOT NULL,
    completion_tokens INTEGER NOT NULL,
    cost_usd          REAL NOT NULL,
    duration_ms       INTEGER NOT NULL,
    json              TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS findings (
    id            TEXT PRIMARY KEY,
    review_id     TEXT NOT NULL REFERENCES reviews(id),
    checkpoint_id TEXT NOT NULL,
    repo_root     TEXT NOT NULL,
    fingerprint   TEXT NOT NULL,
    status        TEXT NOT NULL,
    lifecycle     TEXT NOT NULL,
    severity      TEXT NOT NULL,
    path          TEXT NOT NULL,
    start_line    INTEGER NOT NULL,
    end_line      INTEGER NOT NULL,
    created_at    TEXT NOT NULL,
    json          TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS findings_repo ON findings(repo_root, lifecycle);
CREATE INDEX IF NOT EXISTS findings_fingerprint ON findings(fingerprint);

CREATE TABLE IF NOT EXISTS feedback (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    finding_id TEXT NOT NULL REFERENCES findings(id),
    verdict    TEXT NOT NULL,
    reason     TEXT,
    created_at TEXT NOT NULL
);
