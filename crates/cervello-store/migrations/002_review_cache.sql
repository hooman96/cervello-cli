-- Successful reviews that may be reused for an identical request (same repo,
-- checkpoint, effective strategy, config hash and provider/model).
CREATE TABLE IF NOT EXISTS review_cache (
    review_id     TEXT PRIMARY KEY REFERENCES reviews(id),
    repo_root     TEXT NOT NULL,
    checkpoint_id TEXT NOT NULL,
    strategy      TEXT NOT NULL,
    config_hash   TEXT NOT NULL,
    provider      TEXT NOT NULL,
    model         TEXT NOT NULL,
    created_at    TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS review_cache_key ON review_cache(repo_root, checkpoint_id, strategy, config_hash, provider, model);
