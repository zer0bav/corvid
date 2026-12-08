-- Typed JSON documents (scopes, filter presets, environments, replay, tamper rules, workflows, ...).
CREATE TABLE docs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    kind        TEXT NOT NULL,
    data        TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);
CREATE INDEX docs_kind ON docs(kind, id);

-- Per-project key/value settings.
CREATE TABLE kv (
    key    TEXT PRIMARY KEY,
    value  TEXT NOT NULL
);

CREATE TABLE findings (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id  INTEGER NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
    title       TEXT NOT NULL,
    description TEXT,
    reporter    TEXT NOT NULL,
    dedupe_key  TEXT,
    host        TEXT NOT NULL,
    path        TEXT NOT NULL,
    hidden      INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT NOT NULL
);
CREATE INDEX findings_reporter ON findings(reporter);
CREATE UNIQUE INDEX findings_dedupe ON findings(dedupe_key) WHERE dedupe_key IS NOT NULL;
