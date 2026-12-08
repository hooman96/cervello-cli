PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE checkpoints (
    id          TEXT PRIMARY KEY,
    repo_root   TEXT NOT NULL,
    base_commit TEXT NOT NULL,
    head_commit TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    json        TEXT NOT NULL
);
INSERT INTO checkpoints VALUES('5036956509858debdb48a242d43f5bd190d3d4133baf2fc239d592e595e6a0d8','@REPO@','1ac87aed67ad2c34489fd40d5fcea27c2d1a74d0','1ac87aed67ad2c34489fd40d5fcea27c2d1a74d0','2026-12-08T07:21:12.085846000Z','{"schema_version":"checkpoint.v1","id":"5036956509858debdb48a242d43f5bd190d3d4133baf2fc239d592e595e6a0d8","repo_root":"@REPO@","head_commit":"1ac87aed67ad2c34489fd40d5fcea27c2d1a74d0","base_commit":"1ac87aed67ad2c34489fd40d5fcea27c2d1a74d0","base_ref":null,"files":[{"path":"app.py","status":"modified","content_sha256":"e1a894022d1a082987b87adecb623438c9e386d86b2b621cff4a5fe7fdf7edc8","size_bytes":32}],"excluded":[],"diff":"diff --git a/app.py b/app.py\nindex 4693ad3..12ee743 100644\n--- a/app.py\n+++ b/app.py\n@@ -1,2 +1,2 @@\n def add(a, b):\n-    return a + b\n+    return a - b\n","created_at":"2026-12-08T07:21:12.085846000Z"}');
CREATE TABLE reviews (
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
INSERT INTO reviews VALUES('5603d9526b3e478484d8e0ea63869501','5036956509858debdb48a242d43f5bd190d3d4133baf2fc239d592e595e6a0d8','@REPO@','B','mock','mock','review.v2','f626634b98021df3c94265b9c8f138425ec2008a12cca46c77e8d64b2af14e19','completed',588,4,0.0,97,'{"schema_version":"review_report.v1","review_id":"5603d9526b3e478484d8e0ea63869501","checkpoint":{"schema_version":"checkpoint.v1","id":"5036956509858debdb48a242d43f5bd190d3d4133baf2fc239d592e595e6a0d8","repo_root":"@REPO@","head_commit":"1ac87aed67ad2c34489fd40d5fcea27c2d1a74d0","base_commit":"1ac87aed67ad2c34489fd40d5fcea27c2d1a74d0","base_ref":null,"files":[{"path":"app.py","status":"modified","content_sha256":"e1a894022d1a082987b87adecb623438c9e386d86b2b621cff4a5fe7fdf7edc8","size_bytes":32}],"excluded":[],"diff":"diff --git a/app.py b/app.py\nindex 4693ad3..12ee743 100644\n--- a/app.py\n+++ b/app.py\n@@ -1,2 +1,2 @@\n def add(a, b):\n-    return a + b\n+    return a - b\n","created_at":"2026-12-08T07:21:12.085846000Z"},"strategy":"B","provider":"mock","model_id":"mock","endpoint":null,"prompt_version":"review.v2","prompt_sha256":"57808d11f39b4747195df81879faae6f20ef3312136b1e940aaf539e25881bc3","config_hash":"f626634b98021df3c94265b9c8f138425ec2008a12cca46c77e8d64b2af14e19","state":"completed","transitions":[{"state":"queued","at":"2026-12-08T07:21:12.085913000Z","note":null},{"state":"snapshotted","at":"2026-12-08T07:21:12.085944000Z","note":"1 changed, 0 excluded"},{"state":"analyzing","at":"2026-12-08T07:21:12.086571000Z","note":"strategy B"},{"state":"verifying","at":"2026-12-08T07:21:12.154456000Z","note":"strategy B executes nothing; findings stay suspected"},{"state":"completed","at":"2026-12-08T07:21:12.154475000Z","note":null}],"findings":[],"context":{"token_budget":12000,"token_estimate":83,"used_ranges":[{"source":"diff","path":"(diff)","start_line":0,"end_line":0},{"source":"changed_file","path":"app.py","start_line":1,"end_line":2}],"truncated":[]},"usage":{"prompt_tokens":588,"completion_tokens":4},"cost_usd":0.0,"duration_ms":97,"invalid_locations":0,"error":null}');
CREATE TABLE findings (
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
CREATE TABLE feedback (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    finding_id TEXT NOT NULL REFERENCES findings(id),
    verdict    TEXT NOT NULL,
    reason     TEXT,
    created_at TEXT NOT NULL
, source TEXT NOT NULL DEFAULT 'human-cli');
CREATE TABLE review_cache (
    review_id     TEXT PRIMARY KEY REFERENCES reviews(id),
    repo_root     TEXT NOT NULL,
    checkpoint_id TEXT NOT NULL,
    strategy      TEXT NOT NULL,
    config_hash   TEXT NOT NULL,
    provider      TEXT NOT NULL,
    model         TEXT NOT NULL,
    created_at    TEXT NOT NULL
);
INSERT INTO review_cache VALUES('5603d9526b3e478484d8e0ea63869501','@REPO@','5036956509858debdb48a242d43f5bd190d3d4133baf2fc239d592e595e6a0d8','B','f626634b98021df3c94265b9c8f138425ec2008a12cca46c77e8d64b2af14e19','mock','mock','2026-12-08T07:21:12.155503000Z');
CREATE TABLE interactions (
    id          TEXT PRIMARY KEY,
    ts          TEXT NOT NULL,
    client      TEXT NOT NULL,
    repo_id     TEXT NOT NULL,
    finding_id  TEXT NOT NULL,
    action      TEXT NOT NULL,
    detail_json TEXT NOT NULL
);
CREATE INDEX findings_repo ON findings(repo_root, lifecycle);
CREATE INDEX findings_fingerprint ON findings(fingerprint);
CREATE INDEX review_cache_key ON review_cache(repo_root, checkpoint_id, strategy, config_hash, provider, model);
CREATE INDEX interactions_finding ON interactions(repo_id, finding_id);
PRAGMA user_version=4;
COMMIT;
