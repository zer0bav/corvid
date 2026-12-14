-- AI assistant: saved conversations (chat and agent transcripts) and token usage.
CREATE TABLE ai_conversations (
    id          INTEGER PRIMARY KEY,
    title       TEXT    NOT NULL,
    kind        TEXT    NOT NULL DEFAULT 'chat',
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL
);

CREATE TABLE ai_messages (
    id               INTEGER PRIMARY KEY,
    conversation_id  INTEGER NOT NULL REFERENCES ai_conversations(id) ON DELETE CASCADE,
    role             TEXT    NOT NULL,
    content          TEXT    NOT NULL,
    tool_calls       TEXT,
    created_at       TEXT    NOT NULL
);
CREATE INDEX ai_messages_conversation ON ai_messages(conversation_id, id);

CREATE TABLE ai_usage (
    model              TEXT    PRIMARY KEY,
    provider           TEXT    NOT NULL,
    prompt_tokens      INTEGER NOT NULL DEFAULT 0,
    completion_tokens  INTEGER NOT NULL DEFAULT 0,
    requests           INTEGER NOT NULL DEFAULT 0,
    updated_at         TEXT    NOT NULL
);
