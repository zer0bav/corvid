-- Out-of-band (OOB) interactions recorded by the built-in DNS/HTTP listeners.
-- App-global, like upstream proxies.
CREATE TABLE oob_interactions (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind         TEXT NOT NULL,           -- dns | http
    correlation  TEXT NOT NULL,           -- payload id extracted from the hostname, or ''
    hostname     TEXT NOT NULL,           -- queried name (DNS) or Host header (HTTP)
    remote_addr  TEXT NOT NULL,           -- source address of the interaction
    detail       TEXT NOT NULL,           -- short summary (query type, request line)
    raw          TEXT NOT NULL DEFAULT '',-- fuller text (request head, etc.)
    created_at   TEXT NOT NULL
);

CREATE INDEX oob_interactions_correlation ON oob_interactions (correlation);
CREATE INDEX oob_interactions_created ON oob_interactions (id DESC);
