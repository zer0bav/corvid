CREATE TABLE auth_tokens (
    access_token   TEXT PRIMARY KEY,
    refresh_token  TEXT NOT NULL UNIQUE,
    kind           TEXT NOT NULL,
    expires_at     TEXT NOT NULL,
    created_at     TEXT NOT NULL
);
