-- Hosted files: small blobs served by the proxy at /files/<name>.
CREATE TABLE hosted_files (
    id          INTEGER PRIMARY KEY,
    name        TEXT    NOT NULL UNIQUE,
    content_id  INTEGER NOT NULL,
    size        INTEGER NOT NULL,
    status      TEXT    NOT NULL DEFAULT 'READY',
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL
);
