-- What each surface (MCP, Claude Code hook, ...) did with a finding. Local
-- only; detail_json holds ids and titles, never source code.
CREATE TABLE IF NOT EXISTS interactions (
    id          TEXT PRIMARY KEY,
    ts          TEXT NOT NULL,
    client      TEXT NOT NULL,
    repo_id     TEXT NOT NULL,
    finding_id  TEXT NOT NULL,
    action      TEXT NOT NULL,
    detail_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS interactions_finding ON interactions(repo_id, finding_id);
