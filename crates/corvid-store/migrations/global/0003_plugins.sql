-- Installed plugin packages and their individual plugins (app-global, like auth tokens).
CREATE TABLE plugin_packages (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    manifest_id   TEXT NOT NULL UNIQUE,
    name          TEXT,
    description   TEXT,
    version       TEXT NOT NULL,
    author_name   TEXT,
    author_email  TEXT,
    author_url    TEXT,
    sponsor_url   TEXT,
    origin        TEXT NOT NULL,          -- STORE | URL | FILE
    installed_at  TEXT NOT NULL
);

CREATE TABLE plugins (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    package_id    INTEGER NOT NULL REFERENCES plugin_packages(id) ON DELETE CASCADE,
    manifest_id   TEXT NOT NULL,          -- manifest-local plugin id
    name          TEXT,
    kind          TEXT NOT NULL,          -- backend | frontend
    runtime       TEXT,                   -- JAVASCRIPT (backend only)
    entrypoint    TEXT,                   -- frontend only
    style         TEXT,                   -- frontend only
    assets        TEXT,                   -- frontend only
    backend_ref   TEXT,                   -- frontend -> backend manifest id
    enabled       INTEGER NOT NULL DEFAULT 1,
    running       INTEGER NOT NULL DEFAULT 0,
    error         TEXT
);

CREATE INDEX idx_plugins_package ON plugins(package_id);
