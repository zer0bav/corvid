CREATE TABLE requests (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    host            TEXT    NOT NULL,
    port            INTEGER NOT NULL,
    is_tls          INTEGER NOT NULL,
    method          TEXT    NOT NULL,
    path            TEXT    NOT NULL,
    query           TEXT    NOT NULL,
    file_extension  TEXT    NOT NULL,
    length          INTEGER NOT NULL,
    source          TEXT    NOT NULL,
    alteration      TEXT    NOT NULL DEFAULT 'NONE',
    edited          INTEGER NOT NULL DEFAULT 0,
    parent_id       INTEGER REFERENCES requests(id),
    raw_id          INTEGER NOT NULL,
    response_id     INTEGER REFERENCES responses(id),
    created_at      TEXT    NOT NULL
);
CREATE INDEX requests_host ON requests(host);
CREATE INDEX requests_created_at ON requests(created_at);
CREATE INDEX requests_source ON requests(source);

CREATE TABLE responses (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    status_code     INTEGER NOT NULL,
    length          INTEGER NOT NULL,
    roundtrip_time  INTEGER NOT NULL,
    alteration      TEXT    NOT NULL DEFAULT 'NONE',
    edited          INTEGER NOT NULL DEFAULT 0,
    raw_id          INTEGER NOT NULL,
    created_at      TEXT    NOT NULL
);

CREATE TABLE requests_metadata (
    request_id  INTEGER PRIMARY KEY REFERENCES requests(id) ON DELETE CASCADE,
    color       TEXT,
    annotation  TEXT
);
