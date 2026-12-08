-- WebSocket (and other duplex) streams, and the messages that flow through them.
CREATE TABLE streams (
    id          INTEGER PRIMARY KEY,
    host        TEXT    NOT NULL,
    port        INTEGER NOT NULL,
    is_tls      INTEGER NOT NULL,
    path        TEXT    NOT NULL,
    direction   TEXT    NOT NULL DEFAULT 'BOTH',
    source      TEXT    NOT NULL,
    protocol    TEXT    NOT NULL DEFAULT 'WS',
    request_id  INTEGER REFERENCES requests(id),
    created_at  TEXT    NOT NULL,
    closed_at   TEXT
);

CREATE INDEX streams_created_at ON streams(created_at);

CREATE TABLE stream_messages (
    id          INTEGER PRIMARY KEY,
    stream_id   INTEGER NOT NULL REFERENCES streams(id),
    direction   TEXT    NOT NULL,
    format      TEXT    NOT NULL,
    length      INTEGER NOT NULL,
    raw_id      INTEGER NOT NULL,
    alteration  TEXT    NOT NULL DEFAULT 'NONE',
    edited      INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL
);

CREATE INDEX stream_messages_stream ON stream_messages(stream_id, id);
