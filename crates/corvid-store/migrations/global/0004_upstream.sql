-- Upstream proxies: outbound connections may be chained through these (app-global).
CREATE TABLE upstream_proxies (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind         TEXT NOT NULL,          -- http | socks5
    enabled      INTEGER NOT NULL DEFAULT 1,
    host         TEXT NOT NULL,
    port         INTEGER NOT NULL,
    is_tls       INTEGER NOT NULL DEFAULT 0,
    sni          TEXT,
    include_dns  INTEGER NOT NULL DEFAULT 0,   -- socks only
    auth_user    TEXT,
    auth_pass    TEXT,
    allowlist    TEXT NOT NULL DEFAULT '[]',   -- JSON array of host globs
    denylist     TEXT NOT NULL DEFAULT '[]',
    rank         REAL NOT NULL DEFAULT 0,       -- lower rank applies first
    created_at   TEXT NOT NULL
);
